//! Configuration types for where step results are kept and what they depend on.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default maximum number of recorded results kept for each step.
pub const DEFAULT_MAX_TREE_ENTRIES: usize = 500;

/// Storage and keying mode for persistent step results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StateMode {
    /// Keep step results for each project folder, under `~/.bivvy/projects/{hash}/`
    /// (default).
    #[default]
    Folder,
    /// Share step results between all worktrees of a git repository, under
    /// `~/.bivvy/repos/{hash}/`.
    #[serde(alias = "shared")]
    Tree,
}

impl StateMode {
    fn is_default(&self) -> bool {
        matches!(self, Self::Folder)
    }
}

/// Controls which dimensions are included in a step's result key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ResultKeyConfig {
    /// Include the operating system and CPU architecture (`{os}-{arch}`) in the key.
    /// Default: `true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub platform: bool,

    /// Include a deterministic hash of the step's resolved command, hooks, YAML
    /// environment variables, and configured `input_files` globs in the key.
    /// Default: `true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub settings: bool,

    /// Include the active Bivvy environment name (e.g., `development`, `ci`) in the key.
    /// Default: `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub environment: bool,

    /// Include the workflow name in the key.
    /// Default: `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub workflow: bool,

    /// Additional environment variable names whose effective values are folded
    /// into the settings hash. Values are hashed and never written to disk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,

    /// Commands whose trimmed standard output is folded into the settings hash
    /// (for example `rustc --version`). If a command exits non-zero, earlier
    /// results are not reused for that run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
}

impl Default for ResultKeyConfig {
    fn default() -> Self {
        Self {
            platform: true,
            settings: true,
            environment: false,
            workflow: false,
            env: Vec::new(),
            commands: Vec::new(),
        }
    }
}

impl ResultKeyConfig {
    /// Return whether all key configuration fields are at their defaults.
    pub fn is_default(&self) -> bool {
        self.platform
            && self.settings
            && !self.environment
            && !self.workflow
            && self.env.is_empty()
            && self.commands.is_empty()
    }

    /// Return whether any settings-hash inputs are enabled.
    pub fn includes_settings_hash(&self) -> bool {
        self.settings || !self.env.is_empty() || !self.commands.is_empty()
    }
}

/// Where step results are kept, and what makes an earlier result stop counting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct StateSettings {
    /// Who shares step results: one project `folder` (default) or, with `tree`, all
    /// worktrees of a git repository.
    #[serde(default, skip_serializing_if = "StateMode::is_default")]
    pub mode: StateMode,

    /// Has no effect anymore and can be removed. Still accepted from older
    /// configurations.
    #[serde(
        default = "default_baseline_branch",
        skip_serializing_if = "is_default_baseline_branch"
    )]
    pub baseline_branch: String,

    /// Components included in the step result key.
    #[serde(default, skip_serializing_if = "ResultKeyConfig::is_default")]
    pub key: ResultKeyConfig,

    /// Maximum number of recorded results kept for each step.
    /// Defaults to `500` when omitted. Must be at least `1` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<usize>,
}

impl Default for StateSettings {
    fn default() -> Self {
        Self {
            mode: StateMode::Folder,
            baseline_branch: default_baseline_branch(),
            key: ResultKeyConfig::default(),
            max_entries: None,
        }
    }
}

impl StateSettings {
    /// Return whether all state settings are at their defaults.
    pub fn is_default(&self) -> bool {
        self.mode.is_default()
            && is_default_baseline_branch(&self.baseline_branch)
            && self.key.is_default()
            && self.max_entries.is_none()
    }

    /// Return whether results are shared between worktrees.
    pub fn is_tree_mode(&self) -> bool {
        matches!(self.mode, StateMode::Tree)
    }

    /// Effective per-scope exact-tree entry cap.
    pub fn effective_max_entries(&self) -> usize {
        self.max_entries.unwrap_or(DEFAULT_MAX_TREE_ENTRIES).max(1)
    }

    /// Validate all configured state settings and return any error messages.
    pub fn validation_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();

        if self.baseline_branch.trim().is_empty() {
            errors.push("settings.state.baseline_branch must not be empty".to_string());
        }

        if let Some(0) = self.max_entries {
            errors.push("settings.state.max_entries must be at least 1".to_string());
        }

        for (idx, var_name) in self.key.env.iter().enumerate() {
            if var_name.trim().is_empty() {
                errors.push(format!(
                    "settings.state.key.env[{idx}] must not be an empty environment variable name"
                ));
            }
        }

        for (idx, command) in self.key.commands.iter().enumerate() {
            if command.trim().is_empty() {
                errors.push(format!(
                    "settings.state.key.commands[{idx}] must not be an empty command"
                ));
            }
        }

        errors
    }
}

/// A validation error discovered in `settings.state` or a step's `input_files` or `result_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateValidationIssue {
    /// Human-readable error message.
    pub message: String,
    /// Step name if this issue applies to a specific step.
    pub step: Option<String>,
    /// Workflow name if this issue applies to a specific workflow override.
    pub workflow: Option<String>,
}

/// Validate `settings.state` and all `input_files` and `result_key` settings across steps,
/// environment overrides, and workflow overrides.
pub fn collect_state_validation_errors(
    config: &super::schema::BivvyConfig,
) -> Vec<StateValidationIssue> {
    let mut issues: Vec<StateValidationIssue> = config
        .settings
        .state
        .validation_errors()
        .into_iter()
        .map(|message| StateValidationIssue {
            message,
            step: None,
            workflow: None,
        })
        .collect();

    for (step_name, step) in &config.steps {
        let patterns = step.execution.input_files.iter().flatten();
        for (idx, pattern) in patterns.enumerate() {
            if let Err(err) = validate_input_pattern(pattern) {
                issues.push(StateValidationIssue {
                    message: format!("Step '{step_name}' input_files[{idx}] is invalid: {err}"),
                    step: Some(step_name.clone()),
                    workflow: None,
                });
            }
        }
        for (env_name, env_override) in &step.scoping.environments {
            if let Some(ref patterns) = env_override.input_files {
                for (idx, pattern) in patterns.iter().enumerate() {
                    if let Err(err) = validate_input_pattern(pattern) {
                        issues.push(StateValidationIssue {
                            message: format!(
                                "Step '{step_name}' environment '{env_name}' input_files[{idx}] is invalid: {err}"
                            ),
                            step: Some(step_name.clone()),
                            workflow: None,
                        });
                    }
                }
            }
        }
    }

    for (wf_name, workflow) in &config.workflows {
        for (step_name, step_override) in &workflow.overrides {
            if let Some(ref patterns) = step_override.input_files {
                for (idx, pattern) in patterns.iter().enumerate() {
                    if let Err(err) = validate_input_pattern(pattern) {
                        issues.push(StateValidationIssue {
                            message: format!(
                                "Workflow '{wf_name}' override for step '{step_name}' input_files[{idx}] is invalid: {err}"
                            ),
                            step: Some(step_name.clone()),
                            workflow: Some(wf_name.clone()),
                        });
                    }
                }
            }
        }
    }

    issues.extend(super::step_result_key::collect_result_key_validation_errors(config));
    issues
}

/// Validate a single step `input_files` glob pattern.
pub fn validate_input_pattern(pattern: &str) -> Result<(), String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err("input pattern must not be empty".to_string());
    }
    if let Some(negated) = trimmed.strip_prefix('!') {
        if negated.trim().is_empty() {
            return Err("negated input pattern '!' must include a path or glob".to_string());
        }
    }
    let path = normalize_input_path(trimmed.strip_prefix('!').unwrap_or(trimmed));
    if names_outside_path(&path) && has_wildcards(&path) {
        return Err(outside_glob_message(trimmed));
    }
    Ok(())
}

pub(crate) fn outside_glob_message(pattern: &str) -> String {
    format!("input pattern '{pattern}' uses a wildcard outside the project folder; name each outside file exactly")
}

pub(crate) fn has_wildcards(pattern: &str) -> bool {
    pattern.contains('*') || pattern.contains('?')
}

/// Return whether a path from [`normalize_input_path`] leads out of the project folder
/// whatever that folder is. A leading `/` does not, because it can mean the project folder.
pub(crate) fn names_outside_path(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or_default();
    let is_drive = first.len() == 2
        && first.ends_with(':')
        && first.starts_with(|c: char| c.is_ascii_alphabetic());
    first == ".." || first == "~" || is_drive
}

/// Use `/` separators, drop leading `./` and resolve `..` without reading the disk.
pub(crate) fn normalize_input_path(raw: &str) -> String {
    let slashed = raw.trim().replace('\\', "/");
    let mut path = slashed.as_str();
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    if !path.split('/').any(|component| component == "..") {
        return path.to_string();
    }

    let is_absolute = path.starts_with('/');
    let mut kept: Vec<&str> = Vec::new();
    for component in path.split('/').filter(|c| !c.is_empty() && *c != ".") {
        let can_go_up = kept.last().is_some_and(|last| !matches!(*last, ".." | "~"));
        match component {
            ".." if can_go_up => {
                kept.pop();
            }
            ".." if is_absolute => {}
            _ => kept.push(component),
        }
    }
    let joined = kept.join("/");
    let suffix = if path.ends_with('/') && !joined.is_empty() {
        "/"
    } else {
        ""
    };
    match (is_absolute, joined.is_empty()) {
        (true, _) => format!("/{joined}{suffix}"),
        (false, true) => ".".to_string(),
        (false, false) => format!("{joined}{suffix}"),
    }
}

fn default_baseline_branch() -> String {
    "main".to_string()
}

fn is_default_baseline_branch(v: &str) -> bool {
    v == "main"
}

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_state_settings_uses_folder_mode_and_omits_when_serialized() {
        let settings = StateSettings::default();
        assert!(settings.is_default());
        assert!(!settings.is_tree_mode());
        assert_eq!(settings.baseline_branch, "main");
        assert!(settings.key.platform);
        assert!(settings.key.settings);
        assert!(!settings.key.environment);
        assert!(!settings.key.workflow);
        assert_eq!(settings.effective_max_entries(), DEFAULT_MAX_TREE_ENTRIES);
        assert!(settings.validation_errors().is_empty());
    }

    #[test]
    fn tree_mode_deserializes_with_aliases_and_custom_key_fields() {
        let yaml = r#"
mode: shared
baseline_branch: trunk
max_entries: 128
key:
  platform: false
  settings: true
  environment: true
  workflow: true
  env:
    - RUSTFLAGS
  commands:
    - rustc --version
"#;
        let parsed: StateSettings = serde_yaml::from_str(yaml).unwrap();
        assert!(parsed.is_tree_mode());
        assert_eq!(parsed.baseline_branch, "trunk");
        assert_eq!(parsed.effective_max_entries(), 128);
        assert!(!parsed.key.platform);
        assert!(parsed.key.settings);
        assert!(parsed.key.environment);
        assert!(parsed.key.workflow);
        assert_eq!(parsed.key.env, vec!["RUSTFLAGS"]);
        assert_eq!(parsed.key.commands, vec!["rustc --version"]);
        assert!(parsed.validation_errors().is_empty());
    }

    #[test]
    fn validation_catches_empty_branch_zero_max_entries_and_empty_key_items() {
        let settings = StateSettings {
            mode: StateMode::Tree,
            baseline_branch: "   ".to_string(),
            max_entries: Some(0),
            key: ResultKeyConfig {
                env: vec!["".to_string()],
                commands: vec!["  ".to_string()],
                ..Default::default()
            },
        };
        let errors = settings.validation_errors();
        assert_eq!(errors.len(), 4);
    }

    #[test]
    fn validate_input_pattern_rejects_empty_and_bare_negation() {
        assert!(validate_input_pattern("src/**/*.rs").is_ok());
        assert!(validate_input_pattern("!docs/**").is_ok());
        assert!(validate_input_pattern("").is_err());
        assert!(validate_input_pattern("   ").is_err());
        assert!(validate_input_pattern("!").is_err());
        assert!(validate_input_pattern("!   ").is_err());
    }

    #[test]
    fn outside_glob_is_a_config_error() {
        let config: crate::config::BivvyConfig = serde_yaml::from_str(
            r#"
steps:
  build:
    command: cargo build
    input_files: ["../shared/**"]
    environments:
      ci:
        input_files: ["src/../../shared/*.toml"]
workflows:
  gate:
    steps: [build]
    overrides:
      build:
        input_files: ["!../shared/?.toml"]
"#,
        )
        .unwrap();

        let messages: Vec<String> = collect_state_validation_errors(&config)
            .into_iter()
            .map(|issue| issue.message)
            .collect();
        assert_eq!(
            messages,
            vec![
                "Step 'build' input_files[0] is invalid: input pattern '../shared/**' uses a wildcard outside the project folder; name each outside file exactly",
                "Step 'build' environment 'ci' input_files[0] is invalid: input pattern 'src/../../shared/*.toml' uses a wildcard outside the project folder; name each outside file exactly",
                "Workflow 'gate' override for step 'build' input_files[0] is invalid: input pattern '!../shared/?.toml' uses a wildcard outside the project folder; name each outside file exactly",
            ]
        );
    }

    #[test]
    fn home_glob_is_rejected_and_exact_outside_files_are_valid() {
        assert_eq!(
            validate_input_pattern("~/tools/*.toml"),
            Err("input pattern '~/tools/*.toml' uses a wildcard outside the project folder; name each outside file exactly".to_string())
        );
        for pattern in [
            "../shared.toml",
            "~/tool.toml",
            "/etc/hosts",
            "src/../lib/**",
            "/src/**",
        ] {
            assert_eq!(validate_input_pattern(pattern), Ok(()), "{pattern}");
        }
    }
}
