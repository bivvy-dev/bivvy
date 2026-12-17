//! Configuration types for state storage mode and tree-keyed step results.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default maximum cached exact-tree results retained per step key scope.
pub const DEFAULT_MAX_TREE_ENTRIES: usize = 500;

/// Storage and keying mode for persistent step results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StateMode {
    /// Store per-step state independently per project directory under
    /// `~/.bivvy/projects/{hash}/` (default).
    #[default]
    Folder,
    /// Key step results to a repo-shared baseline on the baseline branch plus
    /// each worktree's diff against it, stored under `~/.bivvy/repos/{hash}/`.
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
    /// (for example `rustc --version`). If a command exits non-zero, cached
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

/// Project-wide state storage and tree-keyed step result settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct StateSettings {
    /// How step state is scoped and reused: `folder` (default) or `tree`.
    #[serde(default, skip_serializing_if = "StateMode::is_default")]
    pub mode: StateMode,

    /// Branch whose clean passing runs establish each step's shared baseline.
    /// Default: `"main"`.
    #[serde(
        default = "default_baseline_branch",
        skip_serializing_if = "is_default_baseline_branch"
    )]
    pub baseline_branch: String,

    /// Components included in the step result key.
    #[serde(default, skip_serializing_if = "ResultKeyConfig::is_default")]
    pub key: ResultKeyConfig,

    /// Maximum number of exact-tree results retained per step key scope.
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

    /// Return whether tree-keyed shared-baseline result caching is enabled.
    pub fn is_tree_mode(&self) -> bool {
        matches!(self.mode, StateMode::Tree)
    }

    /// Return whether tree-specific options were customized while mode is `folder`.
    pub fn has_tree_only_customizations(&self) -> bool {
        !self.is_tree_mode()
            && (!is_default_baseline_branch(&self.baseline_branch)
                || !self.key.is_default()
                || self.max_entries.is_some())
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

/// A validation error discovered in `settings.state` or step `input_files`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateValidationIssue {
    /// Human-readable error message.
    pub message: String,
    /// Step name if this issue applies to a specific step.
    pub step: Option<String>,
    /// Workflow name if this issue applies to a specific workflow override.
    pub workflow: Option<String>,
}

/// Validate `settings.state` and all `input_files` patterns across steps,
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
        for (idx, pattern) in step.execution.input_files.iter().enumerate() {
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

    issues
}

/// Return whether any step, environment override, or workflow override declares `input_files`.
pub fn has_configured_input_files(config: &super::schema::BivvyConfig) -> bool {
    config.steps.values().any(|step| {
        !step.execution.input_files.is_empty()
            || step.scoping.environments.values().any(|ov| {
                ov.input_files
                    .as_ref()
                    .is_some_and(|patterns| !patterns.is_empty())
            })
    }) || config.workflows.values().any(|wf| {
        wf.overrides.values().any(|ov| {
            ov.input_files
                .as_ref()
                .is_some_and(|patterns| !patterns.is_empty())
        })
    })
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
    Ok(())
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
}
