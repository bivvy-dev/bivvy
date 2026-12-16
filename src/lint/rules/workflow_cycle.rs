//! Circular workflow inclusion detection.
//!
//! This rule detects cycles when workflows include other workflows
//! (directly, via self-inclusion, or transitively).

use crate::config::{find_workflow_cycles, BivvyConfig};
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Detects circular inclusions between workflows.
pub struct WorkflowCycleRule;

impl LintRule for WorkflowCycleRule {
    fn id(&self) -> RuleId {
        RuleId::new("workflow-cycle")
    }

    fn name(&self) -> &str {
        "Workflow Cycle"
    }

    fn description(&self) -> &str {
        "Detects circular workflow inclusions"
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        find_workflow_cycles(config)
            .into_iter()
            .map(|cycle| {
                LintDiagnostic::new(
                    self.id(),
                    self.default_severity(),
                    format!(
                        "Circular workflow inclusion detected: {}",
                        cycle.join(" -> ")
                    ),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(yaml: &str) -> BivvyConfig {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn detects_self_inclusion_cycle() {
        let config = parse(
            r#"
workflows:
  loop:
    steps:
      - workflow: loop
"#,
        );
        let diags = WorkflowCycleRule.check(&config);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule_id, RuleId::new("workflow-cycle"));
        assert_eq!(diags[0].severity, Severity::Error);
        assert!(diags[0].message.contains("loop -> loop"));
    }

    #[test]
    fn detects_indirect_cycle() {
        let config = parse(
            r#"
workflows:
  a:
    steps: [{ workflow: b }]
  b:
    steps: [{ workflow: c }]
  c:
    steps: [{ workflow: a }]
"#,
        );
        let diags = WorkflowCycleRule.check(&config);
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("a -> b -> c -> a"));
    }

    #[test]
    fn allows_diamond_inclusion() {
        let config = parse(
            r#"
steps:
  shared: { command: "cargo --version" }
workflows:
  common:
    steps: [shared]
  left:
    steps: [{ workflow: common }]
  right:
    steps: [{ workflow: common }]
  gate:
    steps: [{ workflow: left }, { workflow: right }]
"#,
        );
        let diags = WorkflowCycleRule.check(&config);
        assert!(diags.is_empty());
    }
}
