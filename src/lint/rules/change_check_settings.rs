//! Validates change checks on the project folder.

use std::path::{Path, PathBuf};

use crate::config::{collect_change_check_errors, BivvyConfig};
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Rule that finds settings a change check on the project folder can't use.
pub struct ChangeCheckSettingsRule {
    project_root: PathBuf,
}

impl ChangeCheckSettingsRule {
    /// Create the rule for the project in `project_root`.
    pub fn new(project_root: &Path) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
        }
    }
}

impl LintRule for ChangeCheckSettingsRule {
    fn id(&self) -> RuleId {
        RuleId::new("change-check-settings")
    }

    fn name(&self) -> &str {
        "Change Check Settings"
    }

    fn description(&self) -> &str {
        "Ensures change checks on the project folder have no baseline, scope or size limit of their own"
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn checks_template_fields(&self) -> bool {
        true
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        collect_change_check_errors(config, &self.project_root)
            .into_iter()
            .map(|issue| LintDiagnostic::new(self.id(), Severity::Error, issue.message))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unusable_setting_is_an_error_and_usable_ones_are_not() {
        let rule = ChangeCheckSettingsRule::new(Path::new("/work/app"));
        for (fields, expected) in [("on_change: fail", 0), ("baseline_git: main", 1)] {
            for target in [".", "/work/app"] {
                let config: BivvyConfig = serde_yaml::from_str(&format!(
                    "steps: {{build: {{command: make, check: {{type: change, target: {target}, {fields}}}}}}}"
                ))
                .unwrap();

                let diagnostics = rule.check(&config);

                assert_eq!(diagnostics.len(), expected, "{target} {fields}");
                assert!(diagnostics
                    .iter()
                    .all(|diagnostic| diagnostic.severity == Severity::Error));
            }
        }
    }
}
