//! Validates `requires_passed` step gate declarations.

use crate::config::state::collect_requires_passed_validation_errors;
use crate::config::BivvyConfig;
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Rule that validates `requires_passed` references and detects cycles.
pub struct RequiresPassedRule;

impl LintRule for RequiresPassedRule {
    fn id(&self) -> RuleId {
        RuleId::new("requires-passed")
    }

    fn name(&self) -> &str {
        "Requires Passed"
    }

    fn description(&self) -> &str {
        "Ensures requires_passed references existing steps with no self-references or cycles"
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        collect_requires_passed_validation_errors(config)
            .into_iter()
            .map(|issue| LintDiagnostic::new(self.id(), Severity::Error, issue.message))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        RequiresPassedConfig, RequiresPassedSpec, StepConfig, StepEnvironmentOverride,
        StepOverride, WorkflowConfig,
    };

    #[test]
    fn valid_requires_passed_produces_no_diagnostics() {
        let mut config = BivvyConfig::default();
        let mut lint = StepConfig::default();
        lint.execution.command = Some("cargo clippy".to_string());
        config.steps.insert("lint".to_string(), lint);

        let mut test = StepConfig::default();
        test.execution.command = Some("cargo test".to_string());
        test.requires_passed = Some(RequiresPassedConfig::Steps(vec!["lint".to_string()]));
        config.steps.insert("test".to_string(), test);

        assert!(RequiresPassedRule.check(&config).is_empty());
    }

    #[test]
    fn detects_undefined_self_and_empty_requires_passed_at_all_levels() {
        let mut config = BivvyConfig::default();
        let mut step = StepConfig::default();
        step.execution.command = Some("cargo test".to_string());
        step.requires_passed = Some(RequiresPassedConfig::Steps(vec![
            "".to_string(),
            "test".to_string(),
            "missing".to_string(),
        ]));
        step.scoping.environments.insert(
            "ci".to_string(),
            StepEnvironmentOverride {
                requires_passed: Some(RequiresPassedConfig::Detailed(RequiresPassedSpec {
                    steps: vec!["env_missing".to_string()],
                    hard: true,
                })),
                ..Default::default()
            },
        );
        config.steps.insert("test".to_string(), step);

        let mut wf = WorkflowConfig::default();
        wf.overrides.insert(
            "test".to_string(),
            StepOverride {
                requires_passed: Some(RequiresPassedConfig::Steps(vec!["wf_missing".to_string()])),
                ..Default::default()
            },
        );
        config.workflows.insert("default".to_string(), wf);

        let diags = RequiresPassedRule.check(&config);
        assert_eq!(diags.len(), 5);
        assert!(diags.iter().all(|d| d.severity == Severity::Error));
        assert!(diags
            .iter()
            .any(|d| d.message.contains("must not be empty")));
        assert!(diags
            .iter()
            .any(|d| d.message.contains("cannot reference itself")));
        assert!(diags.iter().any(|d| d.message.contains("missing")));
        assert!(diags.iter().any(|d| d.message.contains("env_missing")));
        assert!(diags.iter().any(|d| d.message.contains("wf_missing")));
    }

    #[test]
    fn detects_cycle_through_requires_passed_and_depends_on() {
        let mut config = BivvyConfig::default();
        let mut a = StepConfig::default();
        a.execution.command = Some("true".to_string());
        a.requires_passed = Some(RequiresPassedConfig::Steps(vec!["b".to_string()]));
        config.steps.insert("a".to_string(), a);

        let mut b = StepConfig::default();
        b.execution.command = Some("true".to_string());
        b.depends_on = vec!["a".to_string()];
        config.steps.insert("b".to_string(), b);

        let diags = RequiresPassedRule.check(&config);
        assert_eq!(diags.len(), 1);
        assert!(diags[0]
            .message
            .contains("Circular requires_passed dependency"));
    }
}
