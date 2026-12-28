//! Per-step inputs that join a single step's tree-keyed result key.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::schema::BivvyConfig;
use super::state::StateValidationIssue;

/// Extra inputs that decide when one step's recorded result still counts.
///
/// Unlike `settings.state.key`, which applies to every step, these inputs affect
/// only the step that declares them.
///
/// ```
/// use bivvy::config::StepResultKeyConfig;
///
/// let parsed: StepResultKeyConfig =
///     serde_yaml::from_str("env: [COMMIT_MESSAGE]").unwrap();
/// assert_eq!(parsed.env, vec!["COMMIT_MESSAGE"]);
/// assert!(parsed.files);
/// assert!(parsed.validation_errors().is_empty());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct StepResultKeyConfig {
    /// Environment variable names whose values are part of this step's key.
    /// Values are hashed and never written to disk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,

    /// Commands whose standard output is part of this step's key. They run with
    /// the step's environment variables. If a command exits non-zero, the step runs and its result is not recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,

    /// Whether file changes also decide if the step's result still counts.
    /// Default: `true`. When `false`, only `env` and `commands` decide, and
    /// `input_files` is ignored.
    #[serde(default = "files_by_default", skip_serializing_if = "is_true")]
    pub files: bool,
}

impl Default for StepResultKeyConfig {
    fn default() -> Self {
        Self {
            env: Vec::new(),
            commands: Vec::new(),
            files: files_by_default(),
        }
    }
}

impl StepResultKeyConfig {
    /// Return a message for each invalid setting, worded to follow the name of
    /// the step or override that declares it.
    pub fn validation_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        for (idx, name) in self.env.iter().enumerate() {
            if name.trim().is_empty() {
                errors.push(format!(
                    "result_key.env[{idx}] must not be an empty environment variable name"
                ));
            }
        }
        for (idx, command) in self.commands.iter().enumerate() {
            if command.trim().is_empty() {
                errors.push(format!(
                    "result_key.commands[{idx}] must not be an empty command"
                ));
            }
        }
        if !self.files && self.env.is_empty() && self.commands.is_empty() {
            errors.push(
                "result_key sets files: false without any env or commands, so its result would never go stale"
                    .to_string(),
            );
        }
        errors
    }
}

struct ResultKeyDeclaration<'a> {
    owner: String,
    step: &'a str,
    workflow: Option<&'a str>,
    result_key: &'a StepResultKeyConfig,
    has_input_files: bool,
}

fn result_key_declarations(config: &BivvyConfig) -> Vec<ResultKeyDeclaration<'_>> {
    let mut declarations = Vec::new();
    for (step_name, step) in &config.steps {
        if let Some(result_key) = &step.execution.result_key {
            declarations.push(ResultKeyDeclaration {
                owner: format!("Step '{step_name}'"),
                step: step_name,
                workflow: None,
                result_key,
                has_input_files: lists_files(&step.execution.input_files),
            });
        }
        for (env_name, env_override) in &step.scoping.environments {
            if let Some(result_key) = &env_override.result_key {
                declarations.push(ResultKeyDeclaration {
                    owner: format!("Step '{step_name}' environment '{env_name}'"),
                    step: step_name,
                    workflow: None,
                    result_key,
                    has_input_files: lists_files(&env_override.input_files),
                });
            }
        }
    }
    for (workflow_name, workflow) in &config.workflows {
        for (step_name, step_override) in &workflow.overrides {
            if let Some(result_key) = &step_override.result_key {
                declarations.push(ResultKeyDeclaration {
                    owner: format!("Workflow '{workflow_name}' override for step '{step_name}'"),
                    step: step_name,
                    workflow: Some(workflow_name),
                    result_key,
                    has_input_files: lists_files(&step_override.input_files),
                });
            }
        }
    }
    declarations.sort_by(|a, b| a.owner.cmp(&b.owner));
    declarations
}

/// Validate every `result_key` on steps, environment overrides, and workflow overrides.
pub fn collect_result_key_validation_errors(config: &BivvyConfig) -> Vec<StateValidationIssue> {
    result_key_declarations(config)
        .into_iter()
        .flat_map(|declaration| {
            declaration
                .result_key
                .validation_errors()
                .into_iter()
                .map(move |error| StateValidationIssue {
                    message: format!("{} {error}", declaration.owner),
                    step: Some(declaration.step.to_string()),
                    workflow: declaration.workflow.map(str::to_string),
                })
        })
        .collect()
}

/// Return a message for each `result_key` with `files: false` whose step or override
/// also lists `input_files`, which then has no effect.
pub fn collect_ignored_input_files_warnings(config: &BivvyConfig) -> Vec<String> {
    result_key_declarations(config)
        .into_iter()
        .filter(|declaration| !declaration.result_key.files && declaration.has_input_files)
        .map(|declaration| {
            format!(
                "{} sets result_key files: false, so its input_files have no effect; remove one of the two",
                declaration.owner
            )
        })
        .collect()
}

fn lists_files(input_files: &Option<Vec<String>>) -> bool {
    input_files
        .as_ref()
        .is_some_and(|patterns| !patterns.is_empty())
}

fn files_by_default() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG_WITH_RESULT_KEYS_EVERYWHERE: &str = r#"
steps:
  review:
    command: "git status"
    result_key:
      env: [COMMIT_MESSAGE]
      commands: ["git diff --cached --merge-base main"]
      files: false
    environments:
      ci:
        result_key:
          env: [CI_MESSAGE]
workflows:
  gate:
    steps: [review]
    overrides:
      review:
        result_key:
          commands: ["git rev-parse HEAD"]
"#;

    #[test]
    fn result_key_parses_on_steps_environments_and_workflow_overrides() {
        let config: BivvyConfig = serde_yaml::from_str(CONFIG_WITH_RESULT_KEYS_EVERYWHERE).unwrap();
        let step = &config.steps["review"];

        assert_eq!(
            step.execution.result_key,
            Some(StepResultKeyConfig {
                env: vec!["COMMIT_MESSAGE".to_string()],
                commands: vec!["git diff --cached --merge-base main".to_string()],
                files: false,
            })
        );
        let ci_key = step.scoping.environments["ci"].result_key.as_ref().unwrap();
        assert_eq!(ci_key.env, vec!["CI_MESSAGE"]);
        assert!(ci_key.files);
        let gate_key = config.workflows["gate"].overrides["review"]
            .result_key
            .as_ref()
            .unwrap();
        assert_eq!(gate_key.commands, vec!["git rev-parse HEAD"]);

        assert!(collect_result_key_validation_errors(&config).is_empty());
        assert!(config.unknown_field_warnings().is_empty());
    }

    #[test]
    fn omitted_result_key_is_absent_from_serialized_config() {
        let config: BivvyConfig =
            serde_yaml::from_str("steps:\n  lint:\n    command: cargo clippy\n").unwrap();

        assert!(!serde_yaml::to_string(&config)
            .unwrap()
            .contains("result_key"));
    }

    #[test]
    fn unknown_result_key_fields_are_rejected() {
        let error = serde_yaml::from_str::<StepResultKeyConfig>("enviroment: [CI]").unwrap_err();
        assert!(error.to_string().contains("unknown field `enviroment`"));
    }

    #[test]
    fn validation_names_the_owner_of_each_invalid_result_key() {
        let config: BivvyConfig = serde_yaml::from_str(
            r#"
steps:
  review:
    command: "git status"
    result_key:
      env: [" "]
    environments:
      ci:
        result_key:
          commands: [""]
workflows:
  gate:
    steps: [review]
    overrides:
      review:
        result_key:
          files: false
"#,
        )
        .unwrap();

        let issues = collect_result_key_validation_errors(&config);
        let messages: Vec<&str> = issues.iter().map(|issue| issue.message.as_str()).collect();

        assert_eq!(
            messages,
            vec![
                "Step 'review' result_key.env[0] must not be an empty environment variable name",
                "Step 'review' environment 'ci' result_key.commands[0] must not be an empty command",
                "Workflow 'gate' override for step 'review' result_key sets files: false without any env or commands, so its result would never go stale",
            ]
        );
        assert_eq!(issues[2].workflow.as_deref(), Some("gate"));
    }
}
