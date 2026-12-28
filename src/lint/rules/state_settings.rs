//! Validates `settings.state` and step `input_files`, `result_key` and `reuse_recorded_result` settings.

use std::collections::{BTreeMap, HashMap};

use crate::config::state::collect_state_validation_errors;
use crate::config::step_result_key::collect_ignored_input_files_warnings;
use crate::config::{BivvyConfig, StateSettings, StepConfig};
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Rule that validates the settings that decide which recorded results count, and
/// reports those that have no effect.
pub struct StateSettingsRule;

impl LintRule for StateSettingsRule {
    fn id(&self) -> RuleId {
        RuleId::new("state-settings")
    }

    fn name(&self) -> &str {
        "State Settings"
    }

    fn description(&self) -> &str {
        "Validates settings.state, input_files and result_key, and reports settings that have no effect"
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn checks_template_fields(&self) -> bool {
        true
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let errors = collect_state_validation_errors(config)
            .into_iter()
            .map(|issue| LintDiagnostic::new(self.id(), Severity::Error, issue.message));
        let warnings = collect_ignored_input_files_warnings(config)
            .into_iter()
            .chain(baseline_branch_warning(&config.settings.state))
            .chain(redundant_reuse_warnings(config))
            .map(|message| LintDiagnostic::new(self.id(), Severity::Warning, message));
        errors.chain(warnings).collect()
    }
}

fn baseline_branch_warning(settings: &StateSettings) -> Option<String> {
    let is_customized = settings.baseline_branch != StateSettings::default().baseline_branch;
    let is_already_an_error = settings.baseline_branch.trim().is_empty();
    (is_customized && !is_already_an_error)
        .then(|| "settings.state.baseline_branch does nothing anymore; remove it".to_string())
}

fn redundant_reuse_warnings(config: &BivvyConfig) -> Vec<String> {
    places_with_redundant_reuse(config)
        .into_iter()
        .map(|place| {
            format!("{place} sets reuse_recorded_result: true, which does nothing because Bivvy already skips steps that passed with the same inputs; remove it")
        })
        .collect()
}

fn places_with_redundant_reuse(config: &BivvyConfig) -> Vec<String> {
    let default = config.settings.defaults.reuse_recorded_result;
    let mut places = Vec::new();
    if default == Some(true) {
        places.push("settings.defaults".to_string());
    }
    if default == Some(false) {
        return places;
    }
    for (name, step) in sorted(&config.steps) {
        places.extend(redundant_in_step(name, step));
    }
    for (workflow_name, workflow) in sorted(&config.workflows) {
        for (step_name, step_override) in sorted(&workflow.overrides) {
            if step_override.reuse_recorded_result == Some(true)
                && !is_reuse_turned_off_for(config, step_name)
            {
                places.push(format!(
                    "Workflow '{workflow_name}' override for step '{step_name}'"
                ));
            }
        }
    }
    places
}

fn redundant_in_step(name: &str, step: &StepConfig) -> Vec<String> {
    let mut places = Vec::new();
    match step.behavior.reuse_recorded_result {
        Some(false) => return places,
        Some(true) => places.push(format!("Step '{name}'")),
        None => {}
    }
    for (environment, step_override) in sorted(&step.scoping.environments) {
        if step_override.reuse_recorded_result == Some(true) {
            places.push(format!("Step '{name}' environment '{environment}'"));
        }
    }
    places
}

fn is_reuse_turned_off_for(config: &BivvyConfig, step_name: &str) -> bool {
    let in_step = config.steps.get(step_name).is_some_and(|step| {
        step.behavior.reuse_recorded_result == Some(false)
            || step
                .scoping
                .environments
                .values()
                .any(|entry| entry.reuse_recorded_result == Some(false))
    });
    let in_a_workflow = config
        .workflows
        .values()
        .filter_map(|workflow| workflow.overrides.get(step_name))
        .any(|entry| entry.reuse_recorded_result == Some(false));
    in_step || in_a_workflow
}

fn sorted<T>(entries: &HashMap<String, T>) -> BTreeMap<&String, &T> {
    entries.iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ResultKeyConfig, StateMode};

    #[test]
    fn valid_tree_state_settings_produce_no_diagnostics() {
        let mut config = BivvyConfig::default();
        config.settings.state = StateSettings {
            mode: StateMode::Tree,
            baseline_branch: "main".to_string(),
            max_entries: Some(250),
            key: ResultKeyConfig {
                env: vec!["RUSTFLAGS".to_string()],
                commands: vec!["rustc --version".to_string()],
                ..Default::default()
            },
        };
        let mut step = StepConfig::default();
        step.execution.command = Some("cargo test".to_string());
        step.execution.input_files =
            Some(vec!["src/**".to_string(), "!src/generated/**".to_string()]);
        config.steps.insert("test".to_string(), step);

        let diags = StateSettingsRule.check(&config);
        assert!(diags.is_empty());
    }

    #[test]
    fn invalid_state_settings_and_input_patterns_emit_errors() {
        let mut config = BivvyConfig::default();
        config.settings.state = StateSettings {
            mode: StateMode::Tree,
            baseline_branch: "".to_string(),
            max_entries: Some(0),
            key: ResultKeyConfig {
                env: vec!["".to_string()],
                commands: vec![" ".to_string()],
                ..Default::default()
            },
        };
        let mut step = StepConfig::default();
        step.execution.command = Some("cargo test".to_string());
        step.execution.input_files = Some(vec!["".to_string(), "!".to_string()]);
        config.steps.insert("test".to_string(), step);

        let diags = StateSettingsRule.check(&config);
        assert_eq!(diags.len(), 6);
        assert!(diags.iter().all(|d| d.severity == Severity::Error));
        assert!(diags
            .iter()
            .all(|d| d.rule_id == RuleId::new("state-settings")));
    }

    fn warnings(yaml: &str) -> Vec<String> {
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        StateSettingsRule
            .check(&config)
            .into_iter()
            .map(|diagnostic| {
                assert_eq!(diagnostic.severity, Severity::Warning);
                diagnostic.message
            })
            .collect()
    }

    fn redundant_reuse(place: &str) -> String {
        format!("{place} sets reuse_recorded_result: true, which does nothing because Bivvy already skips steps that passed with the same inputs; remove it")
    }

    #[test]
    fn settings_that_work_in_both_modes_give_no_warning() {
        for mode in ["folder", "tree"] {
            let yaml = format!(
                r#"
settings:
  state:
    mode: {mode}
    max_entries: 20
    key:
      environment: true
      env: [RUSTFLAGS]
      commands: ["rustc --version"]
steps:
  lint:
    command: cargo clippy
    input_files: ["src/**"]
    result_key:
      env: [COMMIT_MESSAGE]
    environments:
      ci:
        input_files: ["src/**", "ci/**"]
workflows:
  default:
    steps: [lint]
    overrides:
      lint:
        input_files: ["tests/**"]
"#
            );
            assert_eq!(warnings(&yaml), Vec::<String>::new(), "mode {mode}");
        }
    }

    #[test]
    fn reuse_true_is_reported_wherever_it_is_set_in_both_modes() {
        for mode in ["folder", "tree"] {
            let yaml = format!(
                r#"
settings:
  state:
    mode: {mode}
  defaults:
    reuse_recorded_result: true
steps:
  lint:
    command: cargo clippy
    reuse_recorded_result: true
    environments:
      ci:
        reuse_recorded_result: true
workflows:
  default:
    steps: [lint]
    overrides:
      lint:
        reuse_recorded_result: true
"#
            );
            assert_eq!(
                warnings(&yaml),
                [
                    redundant_reuse("settings.defaults"),
                    redundant_reuse("Step 'lint'"),
                    redundant_reuse("Step 'lint' environment 'ci'"),
                    redundant_reuse("Workflow 'default' override for step 'lint'"),
                ],
                "mode {mode}"
            );
        }
    }

    #[test]
    fn reuse_true_that_overrides_the_default_is_not_reported() {
        let yaml = r#"
settings:
  defaults:
    reuse_recorded_result: false
steps:
  lint:
    command: cargo clippy
    reuse_recorded_result: true
  test:
    command: cargo test
    environments:
      ci:
        reuse_recorded_result: true
  build:
    command: cargo build
workflows:
  default:
    steps: [lint, test, build]
    overrides:
      build:
        reuse_recorded_result: true
"#;
        assert_eq!(warnings(yaml), Vec::<String>::new());
    }

    #[test]
    fn reuse_true_that_overrides_the_step_or_a_narrower_setting_is_not_reported() {
        let yaml = r#"
steps:
  lint:
    command: cargo clippy
    reuse_recorded_result: false
    environments:
      ci:
        reuse_recorded_result: true
  test:
    command: cargo test
    environments:
      ci:
        reuse_recorded_result: false
  build:
    command: cargo build
workflows:
  checks:
    steps: [build]
    overrides:
      build:
        reuse_recorded_result: false
  default:
    steps: [lint, test, { workflow: checks }]
    overrides:
      lint:
        reuse_recorded_result: true
      test:
        reuse_recorded_result: true
      build:
        reuse_recorded_result: true
"#;
        assert_eq!(warnings(yaml), Vec::<String>::new());
    }

    #[test]
    fn reuse_false_is_not_reported() {
        let yaml = r#"
steps:
  lint:
    command: cargo clippy
    reuse_recorded_result: false
"#;
        assert_eq!(warnings(yaml), Vec::<String>::new());
    }

    #[test]
    fn baseline_branch_is_reported_in_both_modes() {
        for mode in ["folder", "tree"] {
            let yaml = format!(
                "settings:
  state:
    mode: {mode}
    baseline_branch: trunk
"
            );
            assert_eq!(
                warnings(&yaml),
                ["settings.state.baseline_branch does nothing anymore; remove it"],
                "mode {mode}"
            );
        }
    }

    #[test]
    fn invalid_result_key_emits_an_error() {
        use crate::config::StepResultKeyConfig;

        let mut step = StepConfig::default();
        step.execution.command = Some("git status".to_string());
        step.execution.result_key = Some(StepResultKeyConfig {
            env: vec!["COMMIT_MESSAGE".to_string()],
            ..Default::default()
        });
        let mut config = BivvyConfig::default();
        config.steps.insert("review".to_string(), step);

        assert!(StateSettingsRule.check(&config).is_empty());

        let review = config.steps.get_mut("review").unwrap();
        review.execution.result_key.as_mut().unwrap().env = vec![String::new()];
        let invalid = StateSettingsRule.check(&config);
        assert_eq!(invalid.len(), 1);
        assert_eq!(invalid[0].severity, Severity::Error);
        assert_eq!(
            invalid[0].message,
            "Step 'review' result_key.env[0] must not be an empty environment variable name"
        );
    }

    #[test]
    fn warns_when_files_false_makes_input_files_have_no_effect() {
        let mut config: BivvyConfig = serde_yaml::from_str(
            r#"
settings:
  state:
    mode: tree
steps:
  review:
    command: git status
    input_files: ["src/**"]
    result_key:
      env: [COMMIT_MESSAGE]
      files: false
"#,
        )
        .unwrap();

        let diags = StateSettingsRule.check(&config);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, Severity::Warning);
        assert_eq!(
            diags[0].message,
            "Step 'review' sets result_key files: false, so its input_files have no effect; remove one of the two"
        );

        let review = config.steps.get_mut("review").unwrap();
        review.execution.input_files = None;
        assert!(StateSettingsRule.check(&config).is_empty());
    }

    #[test]
    fn requires_passed_does_not_need_tree_mode() {
        let config: BivvyConfig = serde_yaml::from_str(
            r#"
steps:
  lint:
    command: cargo clippy
  test:
    command: cargo test
    requires_passed: [lint]
"#,
        )
        .unwrap();

        assert!(StateSettingsRule.check(&config).is_empty());
    }
}
