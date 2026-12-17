//! Validates `settings.run_slots` budget, wait timeout, disk floor, and load limit values.

use crate::config::BivvyConfig;
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Rule that validates machine-wide run-slot settings and pre-run resource guards.
pub struct RunSlotsRule;

impl LintRule for RunSlotsRule {
    fn id(&self) -> RuleId {
        RuleId::new("run-slots")
    }

    fn name(&self) -> &str {
        "Run Slots"
    }

    fn description(&self) -> &str {
        "Validates run_slots budget, wait_timeout, disk floor, and load limit settings"
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        config
            .settings
            .run_slots
            .validation_errors()
            .into_iter()
            .map(|message| LintDiagnostic::new(self.id(), self.default_severity(), message))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        ByteSize, DiskFloorConfig, LoadLimitConfig, ResourceLimitAction, RunSlotsSettings,
        TimeoutValue,
    };

    #[test]
    fn valid_run_slots_settings_produce_no_diagnostics() {
        let mut config = BivvyConfig::default();
        config.settings.run_slots = RunSlotsSettings {
            budget: Some(4),
            wait_timeout: Some(TimeoutValue::Duration("5m".into())),
            disk: Some(DiskFloorConfig {
                min_free: ByteSize::Human("10GiB".into()),
                path: None,
                action: ResourceLimitAction::Refuse,
            }),
            load: Some(LoadLimitConfig {
                max: 8.0,
                action: ResourceLimitAction::Delay,
            }),
        };

        let rule = RunSlotsRule;
        assert!(rule.check(&config).is_empty());
    }

    #[test]
    fn invalid_run_slots_settings_emit_error_diagnostics() {
        let mut config = BivvyConfig::default();
        config.settings.run_slots = RunSlotsSettings {
            budget: Some(0),
            wait_timeout: Some(TimeoutValue::Duration("bad".into())),
            disk: Some(DiskFloorConfig {
                min_free: ByteSize::Human("nope".into()),
                path: None,
                action: ResourceLimitAction::Refuse,
            }),
            load: Some(LoadLimitConfig {
                max: 0.0,
                action: ResourceLimitAction::Refuse,
            }),
        };

        let rule = RunSlotsRule;
        let diags = rule.check(&config);
        assert_eq!(diags.len(), 4);
        assert!(diags.iter().all(|d| d.severity == Severity::Error));
        assert!(diags.iter().all(|d| d.rule_id == RuleId::new("run-slots")));
    }
}
