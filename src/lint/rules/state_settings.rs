//! Validates `settings.state` and step `input_files` glob patterns.

use crate::config::state::{collect_state_validation_errors, has_configured_input_files};
use crate::config::BivvyConfig;
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Rule that validates state storage mode, result key settings, and step input globs.
pub struct StateSettingsRule;

impl LintRule for StateSettingsRule {
    fn id(&self) -> RuleId {
        RuleId::new("state-settings")
    }

    fn name(&self) -> &str {
        "State Settings"
    }

    fn description(&self) -> &str {
        "Validates settings.state and step input_files globs for tree-keyed step results"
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
                || has_configured_input_files(config))
        {
            diagnostics.push(LintDiagnostic::new(
                self.id(),
                Severity::Warning,
                "Tree-keyed state options or step input_files are configured while settings.state.mode is 'folder'; set settings.state.mode: tree to enable shared baselines and diff-based reuse",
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
}
