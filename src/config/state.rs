//! Configuration types for state storage mode and tree-keyed step results.

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default maximum cached exact-tree results retained per step key scope.
pub const DEFAULT_MAX_TREE_ENTRIES: usize = 500;

/// Configuration requiring named steps to have passed on their current inputs
/// before a step may run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RequiresPassedConfig {
    /// Shorthand list of step names (hard gate by default).
    Steps(Vec<String>),
    /// Explicit configuration controlling both the required steps and whether
    /// `--force` can bypass the gate.
    Detailed(RequiresPassedSpec),
}

impl RequiresPassedConfig {
    /// Return the configured required step names in declaration order.
    pub fn steps(&self) -> &[String] {
        match self {
            Self::Steps(steps) => steps,
            Self::Detailed(spec) => &spec.steps,
        }
    }

    /// Return whether this gate is hard (not bypassable by `--force`,
    /// `--force-all`, `force: true`, or skip prompts).
    pub fn is_hard(&self) -> bool {
        match self {
            Self::Steps(_) => true,
            Self::Detailed(spec) => spec.hard,
        }
    }

    /// Return whether no required steps are listed.
    pub fn is_empty(&self) -> bool {
        self.steps().is_empty()
    }

    /// Resolve into deduplicated ordered step names and hardness flag.
    pub fn resolve(&self) -> ResolvedRequiresPassed {
        let mut seen = HashSet::new();
        let mut steps = Vec::new();
        for step in self.steps() {
            if seen.insert(step.clone()) {
                steps.push(step.clone());
            }
        }
        ResolvedRequiresPassed {
            steps,
            hard: self.is_hard(),
        }
    }
}

/// Detailed configuration for a step's `requires_passed` gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequiresPassedSpec {
    /// Named steps that must have a recorded pass on their current inputs.
    #[serde(default)]
    pub steps: Vec<String>,
    /// When `true` (default), `--force`, `--force-all`, `force: true`, and skip
    /// prompts cannot bypass this gate. When `false`, `--force` / `--force-all`
    /// may bypass it.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub hard: bool,
}

/// Resolved cross-run prerequisite pass gate for a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRequiresPassed {
    /// Ordered, deduplicated step names that must have passed on their current inputs.
    pub steps: Vec<String>,
    /// Whether `--force`, `--force-all`, `force: true`, and skip prompts cannot bypass this gate.
    pub hard: bool,
}

impl Default for ResolvedRequiresPassed {
    fn default() -> Self {
        Self {
            steps: Vec::new(),
            hard: true,
        }
    }
}

impl ResolvedRequiresPassed {
    /// Return whether this gate requires no steps.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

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

    issues.extend(super::step_result_key::collect_result_key_validation_errors(config));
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

/// Return whether any step, environment override, or workflow override declares `requires_passed`.
pub fn has_configured_requires_passed(config: &super::schema::BivvyConfig) -> bool {
    config.steps.values().any(|step| {
        step.requires_passed
            .as_ref()
            .is_some_and(|rp| !rp.is_empty())
            || step
                .scoping
                .environments
                .values()
                .any(|ov| ov.requires_passed.as_ref().is_some_and(|rp| !rp.is_empty()))
    }) || config.workflows.values().any(|wf| {
        wf.overrides
            .values()
            .any(|ov| ov.requires_passed.as_ref().is_some_and(|rp| !rp.is_empty()))
    })
}

/// Return whether any default, step, environment override, or workflow override
/// explicitly enables `reuse_recorded_result: true`.
pub fn has_configured_reuse_recorded_result(config: &super::schema::BivvyConfig) -> bool {
    config.settings.defaults.reuse_recorded_result == Some(true)
        || config.steps.values().any(|step| {
            step.behavior.reuse_recorded_result == Some(true)
                || step
                    .scoping
                    .environments
                    .values()
                    .any(|ov| ov.reuse_recorded_result == Some(true))
        })
        || config.workflows.values().any(|wf| {
            wf.overrides
                .values()
                .any(|ov| ov.reuse_recorded_result == Some(true))
        })
}

/// Validate all `requires_passed` declarations across steps, environment overrides,
/// and workflow overrides (undefined steps, empty names, self-references, and cycles).
pub fn collect_requires_passed_validation_errors(
    config: &super::schema::BivvyConfig,
) -> Vec<StateValidationIssue> {
    let mut issues = Vec::new();

    let mut step_names: Vec<&String> = config.steps.keys().collect();
    step_names.sort();

    for step_name in &step_names {
        let step = &config.steps[*step_name];
        if let Some(ref rp) = step.requires_passed {
            validate_requires_passed_list(
                config,
                step_name,
                rp.steps(),
                &format!("Step '{step_name}'"),
                None,
                &mut issues,
            );
        }

        let mut env_names: Vec<&String> = step.scoping.environments.keys().collect();
        env_names.sort();
        for env_name in env_names {
            let env_ov = &step.scoping.environments[env_name];
            if let Some(ref rp) = env_ov.requires_passed {
                validate_requires_passed_list(
                    config,
                    step_name,
                    rp.steps(),
                    &format!("Step '{step_name}' environment '{env_name}'"),
                    None,
                    &mut issues,
                );
            }
        }
    }

    let mut wf_names: Vec<&String> = config.workflows.keys().collect();
    wf_names.sort();
    for wf_name in wf_names {
        let wf = &config.workflows[wf_name];
        let mut ov_names: Vec<&String> = wf.overrides.keys().collect();
        ov_names.sort();
        for step_name in ov_names {
            let step_ov = &wf.overrides[step_name];
            if let Some(ref rp) = step_ov.requires_passed {
                validate_requires_passed_list(
                    config,
                    step_name,
                    rp.steps(),
                    &format!("Workflow '{wf_name}' override for step '{step_name}'"),
                    Some(wf_name.as_str()),
                    &mut issues,
                );
            }
        }
    }

    collect_requires_passed_cycles(config, &step_names, &mut issues);

    issues
}

fn validate_requires_passed_list(
    config: &super::schema::BivvyConfig,
    owner_step: &str,
    required: &[String],
    label: &str,
    workflow: Option<&str>,
    issues: &mut Vec<StateValidationIssue>,
) {
    for (idx, req) in required.iter().enumerate() {
        if req.trim().is_empty() {
            issues.push(StateValidationIssue {
                message: format!("{label} requires_passed[{idx}] must not be empty"),
                step: Some(owner_step.to_string()),
                workflow: workflow.map(str::to_string),
            });
        } else if req == owner_step {
            issues.push(StateValidationIssue {
                message: format!(
                    "{label} requires_passed cannot reference itself ('{owner_step}')"
                ),
                step: Some(owner_step.to_string()),
                workflow: workflow.map(str::to_string),
            });
        } else if !config.steps.contains_key(req) {
            issues.push(StateValidationIssue {
                message: format!("{label} requires_passed references undefined step '{req}'"),
                step: Some(owner_step.to_string()),
                workflow: workflow.map(str::to_string),
            });
        }
    }
}

fn collect_requires_passed_cycles(
    config: &super::schema::BivvyConfig,
    sorted_steps: &[&String],
    issues: &mut Vec<StateValidationIssue>,
) {
    let mut reported: HashSet<String> = HashSet::new();

    for start in sorted_steps {
        let mut path: Vec<String> = Vec::new();
        let mut used_requires_passed: Vec<bool> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        if let Some(cycle) = find_requires_passed_cycle(
            config,
            start,
            &mut visited,
            &mut path,
            &mut used_requires_passed,
        ) {
            let mut key_nodes: Vec<&str> = cycle[..cycle.len().saturating_sub(1)]
                .iter()
                .map(String::as_str)
                .collect();
            key_nodes.sort_unstable();
            let cycle_key = key_nodes.join(",");
            if reported.insert(cycle_key) {
                issues.push(StateValidationIssue {
                    message: format!(
                        "Circular requires_passed dependency detected: {}",
                        cycle.join(" -> ")
                    ),
                    step: Some((*start).clone()),
                    workflow: None,
                });
            }
        }
    }
}

fn find_requires_passed_cycle(
    config: &super::schema::BivvyConfig,
    current: &str,
    visited: &mut HashSet<String>,
    path: &mut Vec<String>,
    edge_is_rp: &mut Vec<bool>,
) -> Option<Vec<String>> {
    if let Some(pos) = path.iter().position(|n| n == current) {
        let cycle_uses_rp = edge_is_rp[pos..].iter().any(|&flag| flag);
        if cycle_uses_rp {
            let mut cycle = path[pos..].to_vec();
            cycle.push(current.to_string());
            return Some(cycle);
        }
        return None;
    }

    if visited.contains(current) {
        return None;
    }

    visited.insert(current.to_string());
    path.push(current.to_string());

    if let Some(step) = config.steps.get(current) {
        if let Some(ref rp) = step.requires_passed {
            for req in rp.steps() {
                if req != current && config.steps.contains_key(req) {
                    edge_is_rp.push(true);
                    if let Some(cycle) =
                        find_requires_passed_cycle(config, req, visited, path, edge_is_rp)
                    {
                        return Some(cycle);
                    }
                    edge_is_rp.pop();
                }
            }
        }

        for dep in &step.depends_on {
            if dep != current && config.steps.contains_key(dep) {
                edge_is_rp.push(false);
                if let Some(cycle) =
                    find_requires_passed_cycle(config, dep, visited, path, edge_is_rp)
                {
                    return Some(cycle);
                }
                edge_is_rp.pop();
            }
        }
    }

    path.pop();
    None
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

    #[test]
    fn requires_passed_parses_shorthand_and_detailed_forms() {
        let shorthand: RequiresPassedConfig = serde_yaml::from_str("[lint, review, lint]").unwrap();
        assert!(shorthand.is_hard());
        let resolved = shorthand.resolve();
        assert_eq!(resolved.steps, vec!["lint", "review"]);
        assert!(resolved.hard);

        let detailed_default_hard: RequiresPassedConfig =
            serde_yaml::from_str("steps: [lint]\n").unwrap();
        assert!(detailed_default_hard.is_hard());
        assert_eq!(detailed_default_hard.steps(), &["lint".to_string()]);

        let soft: RequiresPassedConfig =
            serde_yaml::from_str("steps: [lint, review]\nhard: false\n").unwrap();
        assert!(!soft.is_hard());
        let resolved_soft = soft.resolve();
        assert_eq!(resolved_soft.steps, vec!["lint", "review"]);
        assert!(!resolved_soft.hard);
    }
}
