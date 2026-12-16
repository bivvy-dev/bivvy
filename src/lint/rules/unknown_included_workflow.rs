//! Unknown included workflow detection.
//!
//! This rule detects `{ workflow: <name> }` entries inside a workflow's `steps`
//! list that reference a workflow not defined in the configuration.

use crate::config::{BivvyConfig, WorkflowStepEntry};
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Detects references to undefined workflows inside workflow `steps` lists.
pub struct UnknownIncludedWorkflowRule;

impl LintRule for UnknownIncludedWorkflowRule {
    fn id(&self) -> RuleId {
        RuleId::new("unknown-included-workflow")
    }

    fn name(&self) -> &str {
        "Unknown Included Workflow"
    }

    fn description(&self) -> &str {
        "Ensures all workflows included via `workflow:` entries exist"
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut diagnostics = Vec::new();
        let mut workflow_names: Vec<&String> = config.workflows.keys().collect();
        workflow_names.sort();

        for workflow_name in workflow_names {
            let workflow = &config.workflows[workflow_name];
            for entry in &workflow.steps {
                if let WorkflowStepEntry::Workflow(include) = entry {
                    if !config.workflows.contains_key(&include.workflow) {
                        let mut diag = LintDiagnostic::new(
                            self.id(),
                            self.default_severity(),
                            format!(
                                "Workflow '{}' includes undefined workflow '{}'",
                                workflow_name, include.workflow
                            ),
                        );
                        if !config.workflows.is_empty() {
                            let mut available: Vec<&str> =
                                config.workflows.keys().map(String::as_str).collect();
                            available.sort();
                            diag = diag.with_suggestion(format!(
                                "Define '{}' under `workflows:` or use an existing workflow: {}",
                                include.workflow,
                                available.join(", ")
                            ));
                        }
                        diagnostics.push(diag);
                    }
                }
            }
        }

        diagnostics
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(yaml: &str) -> BivvyConfig {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn detects_unknown_included_workflow() {
        let config = parse(
            r#"
workflows:
  commit-gate:
    steps:
      - workflow: rust-tests
"#,
        );
        let diags = UnknownIncludedWorkflowRule.check(&config);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule_id, RuleId::new("unknown-included-workflow"));
        assert_eq!(diags[0].severity, Severity::Error);
        assert!(diags[0].message.contains("commit-gate"));
        assert!(diags[0].message.contains("rust-tests"));
    }

    #[test]
    fn passes_when_included_workflow_exists() {
        let config = parse(
            r#"
steps:
  test: { command: "cargo test" }
workflows:
  rust-tests:
    steps: [test]
  commit-gate:
    steps:
      - workflow: rust-tests
"#,
        );
        let diags = UnknownIncludedWorkflowRule.check(&config);
        assert!(diags.is_empty());
    }
}
