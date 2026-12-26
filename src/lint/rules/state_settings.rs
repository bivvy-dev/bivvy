//! Validates `settings.state` and step `input_files` and `result_key` settings.

use crate::config::state::{
    collect_state_validation_errors, has_configured_input_files, has_configured_requires_passed,
    has_configured_reuse_recorded_result,
};
use crate::config::step_result_key::has_configured_result_key;
use crate::config::BivvyConfig;
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Rule that validates state storage mode, result key settings, step input globs, and step result keys.
pub struct StateSettingsRule;

impl LintRule for StateSettingsRule {
    fn id(&self) -> RuleId {
        RuleId::new("state-settings")
    }

    fn name(&self) -> &str {
        "State Settings"
    }

    fn description(&self) -> &str {
        "Validates settings.state, step input_files globs, and step result_key inputs for tree-keyed step results"
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut diagnostics: Vec<LintDiagnostic> = collect_state_validation_errors(config)
            .into_iter()
            .map(|issue| LintDiagnostic::new(self.id(), Severity::Error, issue.message))
            .collect();

        if !config.settings.state.is_tree_mode()
            && (config.settings.state.has_tree_only_customizations()
                || has_configured_input_files(config)
                || has_configured_result_key(config)
                || has_configured_requires_passed(config)
                || has_configured_reuse_recorded_result(config))
        {
            diagnostics.push(LintDiagnostic::new(
                self.id(),
                Severity::Warning,
                "Tree-keyed state options, step input_files, result_key, requires_passed, or reuse_recorded_result are configured while settings.state.mode is 'folder'; set settings.state.mode: tree to enable shared baselines, cross-run gates, and diff-based reuse",
            ));
        }

        diagnostics
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ResultKeyConfig, StateMode, StateSettings, StepConfig};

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
        step.execution.input_files = vec!["src/**".to_string(), "!src/generated/**".to_string()];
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
        step.execution.input_files = vec!["".to_string(), "!".to_string()];
        config.steps.insert("test".to_string(), step);

        let diags = StateSettingsRule.check(&config);
        assert_eq!(diags.len(), 6);
        assert!(diags.iter().all(|d| d.severity == Severity::Error));
        assert!(diags
            .iter()
            .all(|d| d.rule_id == RuleId::new("state-settings")));
    }

    #[test]
    fn warns_when_input_files_configured_without_tree_mode() {
        let mut config = BivvyConfig::default();
        let mut step = StepConfig::default();
        step.execution.command = Some("cargo test".to_string());
        step.execution.input_files = vec!["src/**".to_string()];
        config.steps.insert("test".to_string(), step);

        let diags = StateSettingsRule.check(&config);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, Severity::Warning);
        assert!(diags[0].message.contains("settings.state.mode: tree"));
    }

    #[test]
    fn result_key_warns_without_tree_mode_and_errors_when_invalid() {
        use crate::config::StepResultKeyConfig;

        let mut step = StepConfig::default();
        step.execution.command = Some("git status".to_string());
        step.execution.result_key = Some(StepResultKeyConfig {
            env: vec!["COMMIT_MESSAGE".to_string()],
            ..Default::default()
        });
        let mut config = BivvyConfig::default();
        config.steps.insert("review".to_string(), step);

        let folder_mode = StateSettingsRule.check(&config);
        assert_eq!(folder_mode.len(), 1);
        assert_eq!(folder_mode[0].severity, Severity::Warning);

        config.settings.state.mode = StateMode::Tree;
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
    fn warns_when_requires_passed_or_reuse_recorded_result_configured_without_tree_mode() {
        use crate::config::RequiresPassedConfig;

        let mut config = BivvyConfig::default();
        let mut lint = StepConfig::default();
        lint.execution.command = Some("cargo clippy".to_string());
        config.steps.insert("lint".to_string(), lint);

        let mut test = StepConfig::default();
        test.execution.command = Some("cargo test".to_string());
        test.requires_passed = Some(RequiresPassedConfig::Steps(vec!["lint".to_string()]));
        config.steps.insert("test".to_string(), test);

        let diags = StateSettingsRule.check(&config);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, Severity::Warning);

        let mut reuse_config = BivvyConfig::default();
        reuse_config.settings.defaults.reuse_recorded_result = Some(true);
        let reuse_diags = StateSettingsRule.check(&reuse_config);
        assert_eq!(reuse_diags.len(), 1);
        assert_eq!(reuse_diags[0].severity, Severity::Warning);
    }
}
