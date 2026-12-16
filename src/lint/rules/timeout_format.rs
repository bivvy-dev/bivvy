//! Validates that all `timeout` and `no_output_timeout` values parse cleanly.

use crate::config::{BivvyConfig, TimeoutValue};
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Rule that flags any `timeout` or `no_output_timeout` value that fails to parse.
pub struct TimeoutFormatRule;

impl TimeoutFormatRule {
    fn check_field(
        &self,
        value: Option<&TimeoutValue>,
        label: &str,
        diagnostics: &mut Vec<LintDiagnostic>,
    ) {
        if let Some(tv) = value {
            if let Err(err) = tv.parse_duration() {
                diagnostics.push(LintDiagnostic::new(
                    self.id(),
                    self.default_severity(),
                    format!("{label} value '{tv}' is invalid: {err}"),
                ));
            }
        }
    }
}

impl LintRule for TimeoutFormatRule {
    fn id(&self) -> RuleId {
        RuleId::new("timeout-format")
    }

    fn name(&self) -> &str {
        "Timeout Format"
    }

    fn description(&self) -> &str {
        "Validates that timeout and no_output_timeout values parse as durations"
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut diagnostics = Vec::new();

        self.check_field(
            config.settings.defaults.timeout.as_ref(),
            "settings.defaults.timeout",
            &mut diagnostics,
        );
        self.check_field(
            config.settings.defaults.no_output_timeout.as_ref(),
            "settings.defaults.no_output_timeout",
            &mut diagnostics,
        );

        for (step_name, step) in &config.steps {
            self.check_field(
                step.execution.timeout.as_ref(),
                &format!("Step '{step_name}' timeout"),
                &mut diagnostics,
            );
            self.check_field(
                step.execution.no_output_timeout.as_ref(),
                &format!("Step '{step_name}' no_output_timeout"),
                &mut diagnostics,
            );

            for (env_name, env_override) in &step.scoping.environments {
                self.check_field(
                    env_override.timeout.as_ref(),
                    &format!("Step '{step_name}' environment '{env_name}' timeout"),
                    &mut diagnostics,
                );
                self.check_field(
                    env_override.no_output_timeout.as_ref(),
                    &format!("Step '{step_name}' environment '{env_name}' no_output_timeout"),
                    &mut diagnostics,
                );
            }
        }

        for (workflow_name, workflow) in &config.workflows {
            for (step_name, step_override) in &workflow.overrides {
                self.check_field(
                    step_override.timeout.as_ref(),
                    &format!("Workflow '{workflow_name}' override for step '{step_name}' timeout"),
                    &mut diagnostics,
                );
                self.check_field(
                    step_override.no_output_timeout.as_ref(),
                    &format!(
                        "Workflow '{workflow_name}' override for step '{step_name}' no_output_timeout"
                    ),
                    &mut diagnostics,
                );
            }
        }

        diagnostics
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::schema::{StepEnvironmentOverride, StepOverride, WorkflowConfig};
    use crate::config::StepConfig;
    use std::collections::HashMap;

    #[test]
    fn valid_timeouts_produce_no_diagnostics() {
        let mut config = BivvyConfig::default();
        config.settings.defaults.timeout = Some(TimeoutValue::Duration("10m".to_string()));
        config.settings.defaults.no_output_timeout = Some(TimeoutValue::Seconds(120));

        let mut step = StepConfig::default();
        step.execution.timeout = Some(TimeoutValue::Seconds(60));
        step.execution.no_output_timeout = Some(TimeoutValue::Duration("none".to_string()));
        config.steps.insert("test".to_string(), step);

        let rule = TimeoutFormatRule;
        assert!(rule.check(&config).is_empty());
    }

    #[test]
    fn invalid_defaults_and_step_timeouts_are_reported() {
        let mut config = BivvyConfig::default();
        config.settings.defaults.timeout = Some(TimeoutValue::Duration("bad".to_string()));
        config.settings.defaults.no_output_timeout =
            Some(TimeoutValue::Duration("nope".to_string()));

        let mut step = StepConfig::default();
        step.execution.timeout = Some(TimeoutValue::Duration("5mm".to_string()));
        step.execution.no_output_timeout = Some(TimeoutValue::Duration("30".to_string()));
        step.scoping.environments.insert(
            "ci".to_string(),
            StepEnvironmentOverride {
                timeout: Some(TimeoutValue::Duration("xyz".to_string())),
                no_output_timeout: Some(TimeoutValue::Duration("-1s".to_string())),
                ..Default::default()
            },
        );
        config.steps.insert("test".to_string(), step);

        let mut overrides = HashMap::new();
        overrides.insert(
            "test".to_string(),
            StepOverride {
                timeout: Some(TimeoutValue::Duration("10q".to_string())),
                no_output_timeout: Some(TimeoutValue::Duration("bogus".to_string())),
                ..Default::default()
            },
        );
        config.workflows.insert(
            "gate".to_string(),
            WorkflowConfig {
                overrides,
                ..Default::default()
            },
        );

        let rule = TimeoutFormatRule;
        let diags = rule.check(&config);
        assert_eq!(diags.len(), 8);
        assert!(diags.iter().all(|d| d.severity == Severity::Error));
        assert!(diags
            .iter()
            .all(|d| d.rule_id == RuleId::new("timeout-format")));
    }
}
