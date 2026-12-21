//! Checks for remote URL settings that can be made before anything is downloaded.
//!
//! Covers `scripts:` keys and URLs, `extends:` URLs, and the `auth:` settings
//! of scripts, `extends:` entries and HTTP `template_sources:`. Each problem is
//! reported under exactly one rule.

use crate::config::connect_guard::check_written_url;
use crate::config::extends::validate_extends_url;
use crate::config::remote::{validate_auth_config_url, AuthConfigError};
use crate::config::schema::{AuthConfig, BivvyConfig, ScriptConfig, TemplateSourceKind};
use crate::config::scripts::validate_script_key;

/// The kind of problem found in a remote URL setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteSourceProblem {
    /// A `scripts:` key or URL is invalid.
    InvalidScript,
    /// An `extends:` URL is invalid.
    InvalidExtendsUrl,
    /// Auth headers would be sent over plain HTTP.
    InsecureAuthUrl,
    /// An `auth:` block is incomplete.
    InvalidAuth,
}

impl RemoteSourceProblem {
    /// Every problem kind, in the order rules are listed.
    pub const ALL: [RemoteSourceProblem; 4] = [
        RemoteSourceProblem::InvalidScript,
        RemoteSourceProblem::InvalidExtendsUrl,
        RemoteSourceProblem::InsecureAuthUrl,
        RemoteSourceProblem::InvalidAuth,
    ];

    /// The lint and validation rule id for this problem.
    pub fn rule_id(&self) -> &'static str {
        match self {
            RemoteSourceProblem::InvalidScript => "invalid-script",
            RemoteSourceProblem::InvalidExtendsUrl => "invalid-extends-url",
            RemoteSourceProblem::InsecureAuthUrl => "insecure-auth-url",
            RemoteSourceProblem::InvalidAuth => "invalid-auth",
        }
    }
}

/// One problem found in a remote URL setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSourceIssue {
    /// What kind of problem it is.
    pub problem: RemoteSourceProblem,
    /// The message shown to the user.
    pub message: String,
}

impl RemoteSourceIssue {
    fn new(problem: RemoteSourceProblem, message: impl Into<String>) -> Self {
        Self {
            problem,
            message: message.into(),
        }
    }
}

/// Collect every remote URL problem in a config, without downloading anything.
///
/// # Example
///
/// ```
/// use bivvy::config::{collect_remote_source_issues, BivvyConfig, RemoteSourceProblem};
///
/// let config: BivvyConfig = serde_yaml::from_str(
///     "extends:\n  - url: http://example.com/base.yml\n    auth:\n      type: bearer\n      token_env: GITHUB_TOKEN\n",
/// )
/// .unwrap();
///
/// let issues = collect_remote_source_issues(&config);
/// assert_eq!(issues.len(), 1);
/// assert_eq!(issues[0].problem, RemoteSourceProblem::InsecureAuthUrl);
/// ```
pub fn collect_remote_source_issues(config: &BivvyConfig) -> Vec<RemoteSourceIssue> {
    let mut issues = Vec::new();
    collect_script_issues(config, &mut issues);
    collect_extends_issues(config, &mut issues);
    collect_template_source_issues(config, &mut issues);
    issues
}

fn collect_script_issues(config: &BivvyConfig, issues: &mut Vec<RemoteSourceIssue>) {
    let mut keys: Vec<&String> = config.scripts.keys().collect();
    keys.sort();
    for key in keys {
        collect_one_script_issues(key, &config.scripts[key], issues);
    }
}

fn collect_one_script_issues(
    key: &str,
    script: &ScriptConfig,
    issues: &mut Vec<RemoteSourceIssue>,
) {
    if let Err(err) = validate_script_key(key) {
        issues.push(RemoteSourceIssue::new(
            RemoteSourceProblem::InvalidScript,
            err.to_string(),
        ));
    }
    if script.url.is_empty() {
        issues.push(RemoteSourceIssue::new(
            RemoteSourceProblem::InvalidScript,
            format!("Script '{}' URL cannot be empty", key),
        ));
        return;
    }
    if !script.url.starts_with("http://") && !script.url.starts_with("https://") {
        issues.push(RemoteSourceIssue::new(
            RemoteSourceProblem::InvalidScript,
            format!("Script '{}' URL must be HTTP/HTTPS: {}", key, script.url),
        ));
    } else if let Err(refusal) = check_written_url(&script.url, &script.origin) {
        issues.push(RemoteSourceIssue::new(
            RemoteSourceProblem::InvalidScript,
            refusal.to_string(),
        ));
    }
    if let Some(issue) = auth_issue(&script.url, script.auth.as_ref()) {
        issues.push(RemoteSourceIssue::new(
            issue.problem,
            format!("Script '{}': {}", key, issue.message),
        ));
    }
}

fn collect_extends_issues(config: &BivvyConfig, issues: &mut Vec<RemoteSourceIssue>) {
    for ext in config.extends.iter().flatten() {
        if let Err(err) = validate_extends_url(ext) {
            issues.push(RemoteSourceIssue::new(
                RemoteSourceProblem::InvalidExtendsUrl,
                err.to_string(),
            ));
        }
        issues.extend(auth_issue(&ext.url, ext.auth.as_ref()));
    }
}

fn collect_template_source_issues(config: &BivvyConfig, issues: &mut Vec<RemoteSourceIssue>) {
    let http_sources = config
        .template_sources
        .iter()
        .filter(|source| source.effective_kind() == TemplateSourceKind::Http);
    for source in http_sources {
        issues.extend(auth_issue(&source.url, source.auth.as_ref()));
    }
}

fn auth_issue(url: &str, auth: Option<&AuthConfig>) -> Option<RemoteSourceIssue> {
    let err = validate_auth_config_url(url, auth?).err()?;
    let problem = match err {
        AuthConfigError::InsecureUrl { .. } => RemoteSourceProblem::InsecureAuthUrl,
        AuthConfigError::EmptyTokenEnv { .. } => RemoteSourceProblem::InvalidAuth,
    };
    Some(RemoteSourceIssue::new(problem, err.to_string()))
}

#[cfg(test)]
mod tests;
