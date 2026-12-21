//! Template resolution from multiple sources.
//!
//! Resolution order (first match wins):
//! 1. Project-local (.bivvy/templates/)
//! 2. User-local (~/.bivvy/templates/)
//! 3. Remote (by priority)
//! 4. Built-in

use crate::config::remote_trust::{RemoteTrust, RemoteUrlKind, TrustSession};
use crate::config::schema::TemplateSource as TemplateSourceConfig;
use crate::error::{BivvyError, Result};
use crate::registry::builtin::BuiltinLoader;
use crate::registry::fetch::git::GitUrlWithBackslash;
use crate::registry::local::LocalLoader;
use crate::registry::remote::{RemoteLoader, TrustCheck};
use crate::registry::template::{Template, TemplateSource};
use crate::ui::Prompter;
use std::collections::HashMap;
use std::path::Path;

/// A parsed template reference, optionally qualified by category.
///
/// Template references in config can use `category/name` syntax
/// (e.g., `rust/version-bump`) to disambiguate templates that share
/// a name across categories.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TemplateRef<'a> {
    name: &'a str,
    category: Option<&'a str>,
}

impl<'a> TemplateRef<'a> {
    /// Parse a template reference string.
    ///
    /// Supports two forms:
    /// - `"name"` — unqualified lookup (first match wins)
    /// - `"category/name"` — qualified lookup (must match both name and category)
    fn parse(input: &'a str) -> Self {
        match input.split_once('/') {
            Some((category, name)) if !category.is_empty() && !name.is_empty() => Self {
                name,
                category: Some(category),
            },
            _ => Self {
                name: input,
                category: None,
            },
        }
    }
}

fn remote_template_failure(error: anyhow::Error) -> BivvyError {
    let error = match error.downcast::<crate::config::AddressRefusal>() {
        Ok(refusal) => return BivvyError::RefusedTemplateSource(refusal),
        Err(other) => other,
    };
    let message = format!("Failed to load remote templates: {}", error);
    if error.is::<GitUrlWithBackslash>() {
        BivvyError::InvalidTemplateSourceUrl { message }
    } else {
        BivvyError::ConfigValidationError { message }
    }
}

/// Template registry that resolves templates from multiple sources.
#[derive(Debug, Clone)]
pub struct Registry {
    builtin: BuiltinLoader,
    local: LocalLoader,
    remote: RemoteLoader,
}

impl Registry {
    /// Create a new registry for a project (without remote sources).
    pub fn new(project_root: Option<&Path>) -> Result<Self> {
        Ok(Self {
            builtin: BuiltinLoader::new()?,
            local: LocalLoader::new(project_root)?,
            remote: RemoteLoader::empty(),
        })
    }

    /// Create a registry with remote template sources.
    ///
    /// HTTP sources go through the shared template cache; Git sources are
    /// cloned (or updated) into a `git/` subdirectory of the cache root.
    /// Git source URLs are validated up front: only `https://`, `ssh://`,
    /// `git://`, and `git@` SCP-style URLs are accepted.
    ///
    /// `trust_check` runs for each source URL after these checks and before
    /// it is fetched.
    pub fn with_remote_sources(
        project_root: Option<&Path>,
        sources: &[TemplateSourceConfig],
        trust_check: &mut TrustCheck<'_>,
    ) -> Result<Self> {
        use crate::config::schema::TemplateSourceKind;
        use crate::registry::fetch::validate_git_url;

        for source in sources {
            match source.effective_kind() {
                TemplateSourceKind::Git => {
                    validate_git_url(&source.url).map_err(|e| {
                        BivvyError::InvalidTemplateSourceUrl {
                            message: format!("Invalid git template source URL: {}", e),
                        }
                    })?;
                }
                TemplateSourceKind::Http => {
                    if source.auth.is_some() {
                        crate::config::remote::validate_auth_https_url(&source.url).map_err(
                            |e| BivvyError::ConfigValidationError {
                                message: e.to_string(),
                            },
                        )?;
                    }
                }
            }
        }

        let http_fetcher = crate::registry::fetch::HttpFetcher::new();
        let cache_dir = crate::cache::default_cache_dir();
        let git_fetcher = crate::registry::fetch::GitFetcher::new(cache_dir.join("git"));
        let cache = crate::cache::CacheStore::new(cache_dir);

        let remote = RemoteLoader::new(sources, &http_fetcher, &git_fetcher, &cache, trust_check)
            .map_err(remote_template_failure)?;

        Ok(Self {
            builtin: BuiltinLoader::new()?,
            local: LocalLoader::new(project_root)?,
            remote,
        })
    }

    /// Create the registry for a project's `template_sources:`, asking
    /// before each source URL that is not yet trusted.
    ///
    /// Returns a registry without remote templates when there are no
    /// sources. A refused URL fails with [`BivvyError::UntrustedUrl`] or
    /// [`BivvyError::UntrustedUrlDeclined`] before it is fetched.
    pub fn for_config(
        project_root: &Path,
        sources: &[TemplateSourceConfig],
        trust: &RemoteTrust,
        prompter: &mut dyn Prompter,
    ) -> Result<Self> {
        if sources.is_empty() {
            return Self::new(Some(project_root));
        }

        let mut session = TrustSession::open(trust)?;
        let registry = Self::with_remote_sources(Some(project_root), sources, &mut |url: &str| {
            session.verify(url, RemoteUrlKind::TemplateSource, prompter)
        });
        let registry = registry.map_err(|err| session.take_error().unwrap_or(err))?;
        session.finish()?;
        Ok(registry)
    }

    /// Create a registry with a pre-loaded remote loader (for testing).
    #[cfg(test)]
    pub(crate) fn with_remote_loader(
        project_root: Option<&Path>,
        remote: RemoteLoader,
    ) -> Result<Self> {
        Ok(Self {
            builtin: BuiltinLoader::new()?,
            local: LocalLoader::new(project_root)?,
            remote,
        })
    }

    /// Warnings collected while loading remote template sources (for example offline fallback).
    pub fn warnings(&self) -> &[String] {
        self.remote.warnings()
    }

    /// Resolve a template by name, with optional `category/name` syntax.
    ///
    /// Template references can be:
    /// - `"name"` — unqualified lookup (first match wins)
    /// - `"category/name"` — qualified lookup (must match both name and category)
    ///
    /// Resolution order (first match wins):
    /// 1. Project-local (.bivvy/templates/)
    /// 2. User-local (~/.bivvy/templates/)
    /// 3. Remote (by priority)
    /// 4. Built-in
    pub fn resolve(&self, input: &str) -> Result<(&Template, TemplateSource)> {
        let tref = TemplateRef::parse(input);

        let local_result = match tref.category {
            Some(cat) => self.local.get_with_source_by_category(tref.name, cat),
            None => self.local.get_with_source(tref.name),
        };
        if let Some((template, source)) = local_result {
            return Ok((template, source));
        }

        let remote_result = match tref.category {
            Some(cat) => self.remote.get_with_priority_by_category(tref.name, cat),
            None => self.remote.get_with_priority(tref.name),
        };
        if let Some((template, priority)) = remote_result {
            return Ok((template, TemplateSource::Remote { priority }));
        }

        let builtin_result = match tref.category {
            Some(cat) => self.builtin.get_by_category(tref.name, cat),
            None => self.builtin.get(tref.name),
        };
        if let Some(template) = builtin_result {
            return Ok((template, TemplateSource::Builtin));
        }

        if !self.remote.source_errors().is_empty() {
            return Err(BivvyError::ConfigValidationError {
                message: format!(
                    "Unknown template '{}'. Remote template source error(s): {}",
                    input,
                    self.remote.source_errors().join("; ")
                ),
            });
        }

        Err(BivvyError::UnknownTemplate {
            name: input.to_string(),
        })
    }

    /// Get a template by name (without source info).
    ///
    /// Supports `category/name` syntax for qualified lookups.
    pub fn get(&self, input: &str) -> Option<&Template> {
        self.resolve(input).ok().map(|(t, _)| t)
    }

    /// Check if a template exists.
    ///
    /// Supports `category/name` syntax for qualified lookups.
    pub fn has(&self, input: &str) -> bool {
        let tref = TemplateRef::parse(input);
        match tref.category {
            Some(cat) => {
                self.local
                    .get_with_source_by_category(tref.name, cat)
                    .is_some()
                    || self
                        .remote
                        .get_with_priority_by_category(tref.name, cat)
                        .is_some()
                    || self.builtin.get_by_category(tref.name, cat).is_some()
            }
            None => {
                self.local.has(tref.name)
                    || self.remote.has(tref.name)
                    || self.builtin.get(tref.name).is_some()
            }
        }
    }

    /// Get all available template names.
    pub fn all_template_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .builtin
            .template_names()
            .into_iter()
            .map(|s| s.to_string())
            .collect();

        for name in self.remote.template_names() {
            if !names.contains(&name.to_string()) {
                names.push(name.to_string());
            }
        }

        for name in self.local.template_names() {
            if !names.contains(&name.to_string()) {
                names.push(name.to_string());
            }
        }

        names.sort();
        names
    }

    /// Get templates in detection order for `bivvy init`.
    pub fn detection_order(&self) -> Vec<&Template> {
        self.builtin.detection_order()
    }

    /// Get the builtin loader (for manifest access).
    pub fn builtin(&self) -> &BuiltinLoader {
        &self.builtin
    }

    /// Validate inputs against a template's input contract.
    pub fn validate_inputs(
        &self,
        template_name: &str,
        inputs: &HashMap<String, serde_yaml::Value>,
    ) -> Result<Vec<String>> {
        let template = self
            .get(template_name)
            .ok_or_else(|| BivvyError::UnknownTemplate {
                name: template_name.to_string(),
            })?;

        let mut errors = Vec::new();

        for (name, contract) in &template.inputs {
            if let Err(e) = contract.validate(name, inputs.get(name)) {
                errors.push(e);
            }
        }

        for key in inputs.keys() {
            if !template.inputs.contains_key(key) {
                errors.push(format!(
                    "Unknown input '{}' for template '{}'",
                    key, template_name
                ));
            }
        }

        Ok(errors)
    }

    /// Get effective input values (provided + defaults).
    pub fn effective_inputs(
        &self,
        template_name: &str,
        provided: &HashMap<String, serde_yaml::Value>,
    ) -> Result<HashMap<String, serde_yaml::Value>> {
        let template = self
            .get(template_name)
            .ok_or_else(|| BivvyError::UnknownTemplate {
                name: template_name.to_string(),
            })?;

        let mut effective = HashMap::new();

        for (name, contract) in &template.inputs {
            if let Some(value) = contract.effective_value(provided.get(name)) {
                effective.insert(name.clone(), value.clone());
            }
        }

        Ok(effective)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::connect_guard::UrlSource;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn registry_resolves_builtin() {
        let registry = Registry::new(None).unwrap();
        let (template, source) = registry.resolve("brew-bundle").unwrap();
        assert_eq!(template.name, "brew-bundle");
        assert_eq!(source, TemplateSource::Builtin);
    }

    #[test]
    fn registry_fails_for_unknown() {
        let registry = Registry::new(None).unwrap();
        let result = registry.resolve("nonexistent");
        assert!(matches!(result, Err(BivvyError::UnknownTemplate { .. })));
    }

    #[test]
    fn registry_prefers_local_over_builtin() {
        let temp = TempDir::new().unwrap();
        let templates_dir = temp.path().join(".bivvy").join("templates").join("steps");
        fs::create_dir_all(&templates_dir).unwrap();

        let custom_brew = r#"
name: brew
description: "Custom brew override"
category: custom
step:
  command: "echo custom brew"
"#;
        fs::write(templates_dir.join("brew.yml"), custom_brew).unwrap();

        let registry = Registry::new(Some(temp.path())).unwrap();
        let (template, source) = registry.resolve("brew").unwrap();

        assert_eq!(template.description, "Custom brew override");
        assert_eq!(source, TemplateSource::Project);
    }

    #[test]
    fn registry_has_works() {
        let registry = Registry::new(None).unwrap();
        assert!(registry.has("brew-bundle"));
        assert!(!registry.has("nonexistent"));
    }

    #[test]
    fn registry_all_names_includes_builtin() {
        let registry = Registry::new(None).unwrap();
        let names = registry.all_template_names();
        assert!(names.contains(&"system/brew-bundle".to_string()));
    }

    #[test]
    fn registry_get_convenience_method() {
        let registry = Registry::new(None).unwrap();
        assert!(registry.get("brew-bundle").is_some());
        assert!(registry.get("nonexistent").is_none());
    }

    #[test]
    fn builtin_templates_declare_correct_requires() {
        let registry = Registry::new(None).unwrap();

        let expected: &[(&str, &[&str])] = &[
            ("audit/docker-artifact-audit", &["docker"]),
            ("audit/dotnet-artifact-audit", &["dotnet"]),
            ("audit/elixir-artifact-audit", &["elixir"]),
            ("audit/go-artifact-audit", &["go"]),
            ("audit/java-artifact-audit", &["java"]),
            ("audit/node-artifact-audit", &["node"]),
            ("audit/php-artifact-audit", &["php"]),
            ("audit/python-artifact-audit", &["python"]),
            ("audit/ruby-artifact-audit", &["ruby"]),
            ("audit/rust-artifact-audit", &["rust"]),
            ("audit/swift-artifact-audit", &["swift"]),
            ("common/pre-commit-install", &["pre-commit"]),
            ("containers/docker-compose-up", &["docker"]),
            ("containers/helm-deps", &["helm"]),
            ("dart/dart-pub-get", &["dart"]),
            ("dart/flutter-pub-get", &["flutter"]),
            ("deno/deno-install", &["deno"]),
            ("dotnet/dotnet-restore", &["dotnet"]),
            ("elixir/mix-deps-get", &["elixir"]),
            ("elixir/version-bump", &["elixir"]),
            ("go/version-bump", &["go"]),
            ("gradle/gradle-deps", &["java"]),
            ("gradle/spring-boot-build", &["java"]),
            ("iac/ansible-install", &["ansible"]),
            ("iac/pulumi-install", &["pulumi"]),
            ("iac/terraform-init", &["terraform"]),
            ("install/asdf-elixir", &["asdf"]),
            ("install/asdf-node", &["asdf"]),
            ("install/asdf-php", &["asdf"]),
            ("install/asdf-python", &["asdf"]),
            ("install/asdf-ruby", &["asdf"]),
            ("install/brew-elixir", &["brew"]),
            ("install/brew-go", &["brew"]),
            ("install/brew-node", &["brew"]),
            ("install/brew-php", &["brew"]),
            ("install/brew-python", &["brew"]),
            ("install/brew-ruby", &["brew"]),
            ("install/fnm-node", &["fnm"]),
            ("install/mise-elixir", &["mise"]),
            ("install/mise-node", &["mise"]),
            ("install/mise-php", &["mise"]),
            ("install/mise-python", &["mise"]),
            ("install/mise-ruby", &["mise"]),
            ("install/nvm-node", &["nvm"]),
            ("install/pyenv-python", &["pyenv"]),
            ("install/rbenv-ruby", &["rbenv"]),
            ("install/volta-node", &["volta"]),
            ("java/maven-resolve", &["mvn"]),
            ("monorepo/lerna-bootstrap", &["node"]),
            ("monorepo/nx-build", &["node"]),
            ("monorepo/turbo-build", &["node"]),
            ("node/bun-install", &["node"]),
            ("node/nextjs-build", &["node"]),
            ("node/npm-install", &["node"]),
            ("node/pnpm-install", &["node"]),
            ("node/prisma-migrate", &["node"]),
            ("node/remix-build", &["node"]),
            ("node/version-bump", &["node"]),
            ("node/vite-build", &["node"]),
            ("node/yarn-install", &["node"]),
            ("php/composer-install", &["php"]),
            ("php/laravel-setup", &["php"]),
            ("php/version-bump", &["php"]),
            ("python/alembic-migrate", &["python"]),
            ("python/django-migrate", &["python"]),
            ("python/pip-install", &["python"]),
            ("python/poetry-install", &["python"]),
            ("python/uv-sync", &["python"]),
            ("python/version-bump", &["python"]),
            ("ruby/bundle-install", &["ruby"]),
            ("ruby/rails-db", &["ruby", "bundler"]),
            ("ruby/version-bump", &["ruby"]),
            ("rust/cargo-build", &["rust"]),
            ("rust/diesel-migrate", &["diesel"]),
            ("rust/version-bump", &["rust"]),
            ("system/brew-bundle", &["brew"]),
            ("version_manager/fnm-setup", &["fnm"]),
        ];

        for (name, reqs) in expected {
            let template = registry.get(name).unwrap_or_else(|| {
                panic!("Built-in template '{}' not found", name);
            });
            let actual: Vec<&str> = template.step.requires.iter().map(|s| s.as_str()).collect();
            assert_eq!(
                actual, *reqs,
                "Template '{}' has wrong requires: {:?}",
                name, actual
            );
        }
    }

    #[test]
    fn all_templates_with_requires_are_covered_by_property_test() {
        let registry = Registry::new(None).unwrap();

        let templates_with_requires: Vec<String> = registry
            .all_template_names()
            .into_iter()
            .filter(|name| {
                registry
                    .get(name)
                    .map(|t| !t.step.requires.is_empty())
                    .unwrap_or(false)
            })
            .collect();

        let expected_count = 77;
        assert_eq!(
            templates_with_requires.len(),
            expected_count,
            "Number of templates with requires changed. Update \
             builtin_templates_declare_correct_requires and this count.\n\
             Templates with requires:\n{}",
            templates_with_requires
                .iter()
                .map(|n| format!("  {}", n))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    #[test]
    fn all_template_requires_exist_in_requirement_registry() {
        use crate::requirements::registry::RequirementRegistry;
        use std::collections::HashSet;

        let template_registry = Registry::new(None).unwrap();
        let req_registry = RequirementRegistry::new();
        let known: HashSet<&str> = req_registry.known_names().into_iter().collect();

        let mut missing: Vec<(String, String)> = Vec::new();

        for name in template_registry.all_template_names() {
            if let Some(template) = template_registry.get(&name) {
                for req in &template.step.requires {
                    if !known.contains(req.as_str()) {
                        missing.push((name.clone(), req.clone()));
                    }
                }
            }
        }

        assert!(
            missing.is_empty(),
            "Templates reference requirements not in the registry:\n{}",
            missing
                .iter()
                .map(|(t, r)| format!("  template '{}' requires unknown '{}'", t, r))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    #[test]
    fn install_templates_are_resolvable() {
        let registry = Registry::new(None).unwrap();

        let install_templates = [
            "mise-install",
            "mise-ruby",
            "mise-node",
            "mise-python",
            "brew-install",
            "rust-install",
            "postgres-install",
            "redis-install",
            "docker-install",
        ];

        for name in install_templates {
            let template = registry.get(name).unwrap_or_else(|| {
                panic!("Install template '{}' not found in registry", name);
            });
            assert!(
                template.step.command.is_some(),
                "Install template '{}' has no command",
                name
            );
        }
    }

    #[test]
    fn registry_detection_order() {
        let registry = Registry::new(None).unwrap();
        let order = registry.detection_order();
        assert!(!order.is_empty());
    }

    #[test]
    fn validate_inputs_catches_missing_required() {
        let temp = TempDir::new().unwrap();
        let templates_dir = temp.path().join(".bivvy").join("templates").join("steps");
        fs::create_dir_all(&templates_dir).unwrap();

        let template = r#"
name: with-inputs
description: "Template with inputs"
category: test
inputs:
  required_input:
    description: "A required input"
    type: string
    required: true
step:
  command: "echo ${required_input}"
"#;
        fs::write(templates_dir.join("with-inputs.yml"), template).unwrap();

        let registry = Registry::new(Some(temp.path())).unwrap();
        let errors = registry
            .validate_inputs("with-inputs", &HashMap::new())
            .unwrap();

        assert!(!errors.is_empty());
        assert!(errors[0].contains("required") || errors[0].contains("missing"));
    }

    #[test]
    fn validate_inputs_accepts_valid_inputs() {
        let temp = TempDir::new().unwrap();
        let templates_dir = temp.path().join(".bivvy").join("templates").join("steps");
        fs::create_dir_all(&templates_dir).unwrap();

        let template = r#"
name: with-inputs
description: "Template with inputs"
category: test
inputs:
  name:
    description: "A name"
    type: string
    required: true
step:
  command: "echo ${name}"
"#;
        fs::write(templates_dir.join("with-inputs.yml"), template).unwrap();

        let registry = Registry::new(Some(temp.path())).unwrap();

        let mut inputs = HashMap::new();
        inputs.insert(
            "name".to_string(),
            serde_yaml::Value::String("test".to_string()),
        );

        let errors = registry.validate_inputs("with-inputs", &inputs).unwrap();
        assert!(errors.is_empty());
    }

    #[test]
    fn validate_inputs_catches_unknown_inputs() {
        let registry = Registry::new(None).unwrap();

        let mut inputs = HashMap::new();
        inputs.insert(
            "unknown".to_string(),
            serde_yaml::Value::String("value".to_string()),
        );

        let errors = registry.validate_inputs("brew-bundle", &inputs).unwrap();
        assert!(errors.iter().any(|e| e.contains("Unknown input")));
    }

    #[test]
    fn effective_inputs_includes_defaults() {
        let temp = TempDir::new().unwrap();
        let templates_dir = temp.path().join(".bivvy").join("templates").join("steps");
        fs::create_dir_all(&templates_dir).unwrap();

        let template = r#"
name: with-default
description: "Template with default"
category: test
inputs:
  mode:
    description: "Mode"
    type: string
    default: "development"
step:
  command: "echo ${mode}"
"#;
        fs::write(templates_dir.join("with-default.yml"), template).unwrap();

        let registry = Registry::new(Some(temp.path())).unwrap();
        let effective = registry
            .effective_inputs("with-default", &HashMap::new())
            .unwrap();

        assert_eq!(effective.get("mode").unwrap().as_str(), Some("development"));
    }

    #[test]
    fn effective_inputs_prefers_provided() {
        let temp = TempDir::new().unwrap();
        let templates_dir = temp.path().join(".bivvy").join("templates").join("steps");
        fs::create_dir_all(&templates_dir).unwrap();

        let template = r#"
name: with-default
description: "Template with default"
category: test
inputs:
  mode:
    description: "Mode"
    type: string
    default: "development"
step:
  command: "echo ${mode}"
"#;
        fs::write(templates_dir.join("with-default.yml"), template).unwrap();

        let registry = Registry::new(Some(temp.path())).unwrap();

        let mut provided = HashMap::new();
        provided.insert(
            "mode".to_string(),
            serde_yaml::Value::String("production".to_string()),
        );

        let effective = registry
            .effective_inputs("with-default", &provided)
            .unwrap();

        assert_eq!(effective.get("mode").unwrap().as_str(), Some("production"));
    }

    use crate::cache::CacheStore;
    use crate::config::schema::TemplateSource as TemplateSourceConfig;
    use crate::registry::fetch::{GitFetcher, HttpFetcher};
    use crate::registry::remote::RemoteLoader;
    use httpmock::prelude::*;

    /// Create an unused GitFetcher pointing at a temp directory, for tests
    /// that exercise only the HTTP path.
    fn unused_git_fetcher(temp: &TempDir) -> GitFetcher {
        GitFetcher::new(temp.path().join("git-clones"))
    }

    fn http_source(url: String) -> TemplateSourceConfig {
        TemplateSourceConfig {
            kind: None,
            url,
            git_ref: None,
            path: None,
            priority: 50,
            timeout: 5,
            cache: None,
            auth: None,
            origin: UrlSource::UserConfig,
        }
    }

    #[test]
    fn for_config_without_sources_skips_trust_store() {
        let project = TempDir::new().unwrap();
        let trust_dir = TempDir::new().unwrap();
        let store_path = trust_dir.path().join("trusted_urls.yml");
        fs::create_dir_all(&store_path).unwrap();
        let trust = RemoteTrust::new(crate::config::TrustPolicy::Reject, store_path);
        let mut ui = crate::ui::MockUI::new();

        let registry = Registry::for_config(project.path(), &[], &trust, &mut ui).unwrap();

        assert!(registry.has("bundle-install"));
        assert!(ui.prompts_shown().is_empty());
    }

    #[test]
    fn for_config_refuses_untrusted_source_with_typed_error() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body("name: nope\n");
        });
        let project = TempDir::new().unwrap();
        let trust_dir = TempDir::new().unwrap();
        let trust = RemoteTrust::new(
            crate::config::TrustPolicy::Reject,
            trust_dir.path().join("trusted_urls.yml"),
        );
        let url = server.url("/templates.yml");
        let mut ui = crate::ui::MockUI::new();

        let result =
            Registry::for_config(project.path(), &[http_source(url.clone())], &trust, &mut ui);

        match result {
            Err(BivvyError::UntrustedUrl { kind, url: refused }) => {
                assert_eq!(kind, "template source");
                assert_eq!(refused, url);
            }
            other => panic!("expected UntrustedUrl, got {:?}", other.map(|_| ())),
        }
        mock.assert_calls(0);
        assert!(!trust.store_path().exists());
    }

    #[test]
    fn for_config_reports_declined_prompt() {
        let project = TempDir::new().unwrap();
        let trust_dir = TempDir::new().unwrap();
        let trust = RemoteTrust::new(
            crate::config::TrustPolicy::Prompt,
            trust_dir.path().join("trusted_urls.yml"),
        );
        let url = "https://example.com/templates.yml".to_string();
        let mut ui = crate::ui::MockUI::new();
        ui.set_prompt_response(&format!("trust_url_{url}"), "no");

        let result =
            Registry::for_config(project.path(), &[http_source(url.clone())], &trust, &mut ui);

        assert!(matches!(
            result,
            Err(BivvyError::UntrustedUrlDeclined { .. })
        ));
        assert_eq!(ui.prompts_shown(), &[format!("trust_url_{url}")]);
    }

    #[test]
    fn for_config_reports_refused_template_source_address_with_typed_error() {
        let project = TempDir::new().unwrap();
        let trust_dir = TempDir::new().unwrap();
        let trust = RemoteTrust::new(
            crate::config::TrustPolicy::Prompt,
            trust_dir.path().join("trusted_urls.yml"),
        );
        let url = "http://169.254.169.254/templates.yml".to_string();
        let mut ui = crate::ui::MockUI::new();

        let result = Registry::for_config(project.path(), &[http_source(url)], &trust, &mut ui);

        let err = result.map(|_| ()).unwrap_err();
        assert!(
            matches!(err, BivvyError::RefusedTemplateSource(_)),
            "got {err:?}"
        );
        assert_eq!(
            err.to_string(),
            "Invalid configuration: Failed to load remote templates: Refusing to connect to 169.254.169.254 for http://169.254.169.254/templates.yml: 169.254.169.254 resolves to the cloud metadata address 169.254.169.254. Use a different URL"
        );
        assert!(ui.prompts_shown().is_empty());
    }

    #[test]
    fn for_config_checks_git_url_before_asking() {
        let project = TempDir::new().unwrap();
        let trust_dir = TempDir::new().unwrap();
        let trust = RemoteTrust::new(
            crate::config::TrustPolicy::Prompt,
            trust_dir.path().join("trusted_urls.yml"),
        );
        let mut source = http_source("file:///tmp/templates".to_string());
        source.kind = Some(crate::config::schema::TemplateSourceKind::Git);
        let mut ui = crate::ui::MockUI::new();

        let result = Registry::for_config(project.path(), &[source], &trust, &mut ui);

        assert!(matches!(
            result,
            Err(BivvyError::InvalidTemplateSourceUrl { ref message }) if message.starts_with("Invalid git template source URL")
        ));
        assert!(ui.prompts_shown().is_empty());
    }

    #[test]
    fn remote_template_failure_reports_backslash_git_url_as_invalid_template_source_url() {
        let url = "https://github.com\\@127.0.0.1/org/repo.git";
        let backslash_error = crate::registry::fetch::git::reject_backslashes(url).unwrap_err();

        let err = crate::registry::resolver::remote_template_failure(backslash_error.into());

        assert!(
            matches!(err, BivvyError::InvalidTemplateSourceUrl { .. }),
            "got {err:?}"
        );
        assert_eq!(
            err.to_string(),
            format!("Invalid configuration: Failed to load remote templates: Git URL must not contain backslashes: {url}\nUse forward slashes in the URL")
        );
    }

    #[test]
    fn remote_template_failure_reports_other_failures_as_config_validation_error() {
        let err = crate::registry::resolver::remote_template_failure(anyhow::anyhow!(
            "Authentication for https://example.invalid/templates.yml requires environment variable 'FAKE_TOKEN', which is not set or empty"
        ));

        assert!(
            matches!(err, BivvyError::ConfigValidationError { .. }),
            "got {err:?}"
        );
        assert_eq!(
            err.to_string(),
            "Invalid configuration: Failed to load remote templates: Authentication for https://example.invalid/templates.yml requires environment variable 'FAKE_TOKEN', which is not set or empty"
        );
    }

    #[test]
    fn registry_resolves_from_remote_http() {
        let server = MockServer::start();

        let template_yaml = r#"
name: remote-tool
description: "Remote tool template"
category: tools
step:
  command: remote-tool run
"#;

        server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body(template_yaml);
        });

        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let fetcher = HttpFetcher::new();
        let git = unused_git_fetcher(&temp);

        let sources = vec![TemplateSourceConfig {
            kind: None,
            url: server.url("/templates.yml"),
            git_ref: None,
            path: None,
            priority: 50,
            timeout: 30,
            cache: None,
            auth: None,
            origin: UrlSource::UserConfig,
        }];

        let remote = RemoteLoader::new(&sources, &fetcher, &git, &cache, &mut |_| Ok(())).unwrap();
        let registry = Registry::with_remote_loader(None, remote).unwrap();

        let (template, source) = registry.resolve("remote-tool").unwrap();
        assert_eq!(template.name, "remote-tool");
        assert_eq!(source, TemplateSource::Remote { priority: 50 });
    }

    #[test]
    fn registry_prefers_local_over_remote() {
        let server = MockServer::start();

        let remote_yaml = r#"
name: brew
description: "Remote brew override"
category: tools
step:
  command: remote-brew
"#;

        server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body(remote_yaml);
        });

        let temp = TempDir::new().unwrap();

        let templates_dir = temp.path().join(".bivvy").join("templates").join("steps");
        fs::create_dir_all(&templates_dir).unwrap();
        fs::write(
            templates_dir.join("brew.yml"),
            r#"
name: brew
description: "Local brew"
category: tools
step:
  command: local-brew
"#,
        )
        .unwrap();

        let cache = CacheStore::new(temp.path().join("cache"));
        let fetcher = HttpFetcher::new();
        let git = unused_git_fetcher(&temp);

        let sources = vec![TemplateSourceConfig {
            kind: None,
            url: server.url("/templates.yml"),
            git_ref: None,
            path: None,
            priority: 50,
            timeout: 30,
            cache: None,
            auth: None,
            origin: UrlSource::UserConfig,
        }];

        let remote = RemoteLoader::new(&sources, &fetcher, &git, &cache, &mut |_| Ok(())).unwrap();
        let registry = Registry::with_remote_loader(Some(temp.path()), remote).unwrap();

        let (template, source) = registry.resolve("brew").unwrap();
        assert_eq!(source, TemplateSource::Project);
        assert_eq!(template.description, "Local brew");
    }

    #[test]
    fn registry_caches_remote_templates() {
        let server = MockServer::start();

        let template_yaml = r#"
name: cached-tool
description: "Cached tool"
category: tools
step:
  command: cached-tool run
"#;

        let mut mock1 = server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200)
                .header("ETag", "\"tpl-cache-1\"")
                .body(template_yaml);
        });

        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let fetcher = HttpFetcher::new();
        let git = unused_git_fetcher(&temp);

        let sources = vec![TemplateSourceConfig {
            kind: None,
            url: server.url("/templates.yml"),
            git_ref: None,
            path: None,
            priority: 50,
            timeout: 30,
            cache: None,
            auth: None,
            origin: UrlSource::UserConfig,
        }];

        let remote1 = RemoteLoader::new(&sources, &fetcher, &git, &cache, &mut |_| Ok(())).unwrap();
        assert!(remote1.has("cached-tool"));
        mock1.assert_calls(1);
        mock1.delete();

        let mock2 = server.mock(|when, then| {
            when.method(GET)
                .path("/templates.yml")
                .header("If-None-Match", "\"tpl-cache-1\"");
            then.status(304);
        });

        let remote2 = RemoteLoader::new(&sources, &fetcher, &git, &cache, &mut |_| Ok(())).unwrap();
        assert_eq!(
            remote2.get("cached-tool").unwrap().step.command.as_deref(),
            Some("cached-tool run")
        );
        mock2.assert_calls(1);
    }

    #[test]
    fn registry_remote_template_in_all_names() {
        let server = MockServer::start();

        let template_yaml = r#"
name: unique-remote-tool
description: "A unique remote tool"
category: tools
step:
  command: unique-tool
"#;

        server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body(template_yaml);
        });

        let temp = TempDir::new().unwrap();
        let cache = CacheStore::new(temp.path().join("cache"));
        let fetcher = HttpFetcher::new();
        let git = unused_git_fetcher(&temp);

        let sources = vec![TemplateSourceConfig {
            kind: None,
            url: server.url("/templates.yml"),
            git_ref: None,
            path: None,
            priority: 50,
            timeout: 30,
            cache: None,
            auth: None,
            origin: UrlSource::UserConfig,
        }];

        let remote = RemoteLoader::new(&sources, &fetcher, &git, &cache, &mut |_| Ok(())).unwrap();
        let registry = Registry::with_remote_loader(None, remote).unwrap();

        let names = registry.all_template_names();
        assert!(
            names.contains(&"tools/unique-remote-tool".to_string()),
            "Remote template should appear in all_template_names: {:?}",
            names
        );
    }

    #[test]
    fn template_ref_parse_unqualified() {
        let tref = TemplateRef::parse("version-bump");
        assert_eq!(tref.name, "version-bump");
        assert_eq!(tref.category, None);
    }

    #[test]
    fn template_ref_parse_qualified() {
        let tref = TemplateRef::parse("rust/version-bump");
        assert_eq!(tref.name, "version-bump");
        assert_eq!(tref.category, Some("rust"));
    }

    #[test]
    fn template_ref_parse_empty_category_is_unqualified() {
        let tref = TemplateRef::parse("/version-bump");
        assert_eq!(tref.name, "/version-bump");
        assert_eq!(tref.category, None);
    }

    #[test]
    fn template_ref_parse_trailing_slash_is_unqualified() {
        let tref = TemplateRef::parse("rust/");
        assert_eq!(tref.name, "rust/");
        assert_eq!(tref.category, None);
    }

    #[test]
    fn template_ref_parse_no_slash() {
        let tref = TemplateRef::parse("brew-bundle");
        assert_eq!(tref.name, "brew-bundle");
        assert_eq!(tref.category, None);
    }

    #[test]
    fn resolve_builtin_with_correct_category() {
        let registry = Registry::new(None).unwrap();
        let (template, source) = registry.resolve("rust/version-bump").unwrap();
        assert_eq!(template.name, "version-bump");
        assert_eq!(template.category, "rust");
        assert_eq!(source, TemplateSource::Builtin);
    }

    #[test]
    fn resolve_builtin_with_wrong_category_fails() {
        let registry = Registry::new(None).unwrap();
        let result = registry.resolve("iac/version-bump");
        assert!(matches!(result, Err(BivvyError::UnknownTemplate { .. })));
    }

    #[test]
    fn has_with_correct_category() {
        let registry = Registry::new(None).unwrap();
        assert!(registry.has("rust/version-bump"));
        assert!(registry.has("system/brew-bundle"));
    }

    #[test]
    fn has_with_wrong_category() {
        let registry = Registry::new(None).unwrap();
        assert!(!registry.has("ruby/brew-bundle"));
        assert!(!registry.has("iac/version-bump"));
    }

    #[test]
    fn get_with_correct_category() {
        let registry = Registry::new(None).unwrap();
        let template = registry.get("rust/cargo-build").unwrap();
        assert_eq!(template.name, "cargo-build");
        assert_eq!(template.category, "rust");
    }

    #[test]
    fn get_with_wrong_category_returns_none() {
        let registry = Registry::new(None).unwrap();
        assert!(registry.get("python/cargo-build").is_none());
    }

    #[test]
    fn resolve_namespaced_prefers_local_over_builtin() {
        let temp = TempDir::new().unwrap();
        let templates_dir = temp.path().join(".bivvy").join("templates").join("steps");
        fs::create_dir_all(&templates_dir).unwrap();

        let custom = r#"
name: version-bump
description: "Custom version-bump"
category: rust
step:
  command: "echo custom"
"#;
        fs::write(templates_dir.join("version-bump.yml"), custom).unwrap();

        let registry = Registry::new(Some(temp.path())).unwrap();
        let (template, source) = registry.resolve("rust/version-bump").unwrap();
        assert_eq!(template.description, "Custom version-bump");
        assert_eq!(source, TemplateSource::Project);
    }

    #[test]
    fn resolve_namespaced_local_wrong_category_falls_through() {
        let temp = TempDir::new().unwrap();
        let templates_dir = temp.path().join(".bivvy").join("templates").join("steps");
        fs::create_dir_all(&templates_dir).unwrap();

        let custom = r#"
name: version-bump
description: "Custom version-bump"
category: custom
step:
  command: "echo custom"
"#;
        fs::write(templates_dir.join("version-bump.yml"), custom).unwrap();

        let registry = Registry::new(Some(temp.path())).unwrap();
        let (template, source) = registry.resolve("rust/version-bump").unwrap();
        assert_eq!(source, TemplateSource::Builtin);
        assert_eq!(template.category, "rust");
    }

    #[test]
    fn unqualified_name_still_works() {
        let registry = Registry::new(None).unwrap();
        let (template, _) = registry.resolve("version-bump").unwrap();
        assert_eq!(template.name, "version-bump");
    }
}
