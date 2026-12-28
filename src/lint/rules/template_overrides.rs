//! Checks project steps against the conditions and settings their template brings along.

use std::collections::BTreeMap;

use crate::checks::{Check, SatisfactionCondition};
use crate::config::{BivvyConfig, StepConfig, StepEnvironmentOverride};
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};
use crate::registry::template::TemplateStep;
use crate::registry::Registry;
use crate::runner::evidence::names_output;

/// Rule that finds steps that replace a template's command but not its checks.
///
/// The template's checks look for what its own command produces, so they can be wrong
/// for another command.
pub struct TemplateCommandOverrideRule {
    registry: Registry,
}

impl TemplateCommandOverrideRule {
    /// Create the rule for the templates in `registry`.
    pub fn new(registry: Registry) -> Self {
        Self { registry }
    }
}

impl LintRule for TemplateCommandOverrideRule {
    fn id(&self) -> RuleId {
        RuleId::new("template-command-override")
    }

    fn name(&self) -> &str {
        "Template Command Override"
    }

    fn description(&self) -> &str {
        "Ensures a step that replaces a template's command also has checks for that command"
    }

    fn default_severity(&self) -> Severity {
        Severity::Warning
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut diagnostics = Vec::new();
        for step in templated_steps(config, &self.registry) {
            if !checks_for_output(step.template) || sets_conditions(step.config) {
                continue;
            }
            let field = if conditions(step.template).is_empty() {
                "checks"
            } else {
                "satisfied_when"
            };
            for place in step.places(step.config.execution.command.is_some(), |settings| {
                settings.command.is_some() && settings.check.is_none()
            }) {
                diagnostics.push(LintDiagnostic::new(
                    self.id(),
                    self.default_severity(),
                    format!(
                        "{place} replaces the command of template '{}' but keeps the template's {field}, which may not match your command. If it doesn't, set {field} for what your command produces",
                        step.template_name
                    ),
                ));
            }
        }
        diagnostics
    }
}

/// Rule that finds checks that are never used, because the template decides with
/// `satisfied_when`.
pub struct UnusedTemplateCheckRule {
    registry: Registry,
}

impl UnusedTemplateCheckRule {
    /// Create the rule for the templates in `registry`.
    pub fn new(registry: Registry) -> Self {
        Self { registry }
    }
}

impl LintRule for UnusedTemplateCheckRule {
    fn id(&self) -> RuleId {
        RuleId::new("unused-template-check")
    }

    fn name(&self) -> &str {
        "Unused Template Check"
    }

    fn description(&self) -> &str {
        "Ensures a check on a templated step is not hidden by the template's satisfied_when"
    }

    fn default_severity(&self) -> Severity {
        Severity::Warning
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut diagnostics = Vec::new();
        for step in templated_steps(config, &self.registry) {
            let is_hidden =
                !conditions(step.template).is_empty() && step.config.satisfied_when.is_none();
            if !is_hidden {
                continue;
            }
            for place in step.places(sets_check(step.config), |settings| settings.check.is_some()) {
                diagnostics.push(LintDiagnostic::new(
                    self.id(),
                    self.default_severity(),
                    format!(
                        "{place} sets a check, but template '{}' decides with satisfied_when, so the check is never used. Set satisfied_when too, or clear it with satisfied_when: []",
                        step.template_name
                    ),
                ));
            }
        }
        diagnostics
    }
}

struct TemplatedStep<'c> {
    name: &'c str,
    config: &'c StepConfig,
    template_name: &'c str,
    template: &'c TemplateStep,
}

impl TemplatedStep<'_> {
    fn places(
        &self,
        in_step: bool,
        in_environment: impl Fn(&StepEnvironmentOverride) -> bool,
    ) -> Vec<String> {
        let step = format!("Step '{}'", self.name);
        let environments: BTreeMap<_, _> = self.config.scoping.environments.iter().collect();
        let in_environments = environments
            .into_iter()
            .filter(|(_, settings)| in_environment(settings))
            .map(|(name, _)| format!("{step} environment '{name}'"));
        in_step
            .then(|| step.clone())
            .into_iter()
            .chain(in_environments)
            .collect()
    }
}

fn templated_steps<'c>(config: &'c BivvyConfig, registry: &'c Registry) -> Vec<TemplatedStep<'c>> {
    let steps: BTreeMap<_, _> = config.steps.iter().collect();
    steps
        .into_iter()
        .filter_map(|(name, step)| {
            let template_name = step.template.as_deref()?;
            Some(TemplatedStep {
                name,
                config: step,
                template_name,
                template: &registry.get(template_name)?.step,
            })
        })
        .collect()
}

fn sets_check(step: &StepConfig) -> bool {
    let has_checks = |checks: &Vec<Check>| !checks.is_empty();
    step.execution.check.is_some() || step.execution.checks.as_ref().is_some_and(has_checks)
}

fn sets_conditions(step: &StepConfig) -> bool {
    step.execution.check.is_some()
        || step.execution.checks.is_some()
        || step.satisfied_when.is_some()
}

fn conditions(template: &TemplateStep) -> &[SatisfactionCondition] {
    template.satisfied_when.as_deref().unwrap_or_default()
}

fn checks_for_output(template: &TemplateStep) -> bool {
    let in_conditions = conditions(template)
        .iter()
        .filter_map(|condition| match condition {
            SatisfactionCondition::Check(check) => Some(check),
            SatisfactionCondition::Ref { .. } => None,
        });
    in_conditions
        .chain(&template.check)
        .chain(template.checks.iter().flatten())
        .any(names_output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    const OUTPUT_CHECK: &str = "check: {type: presence, target: out, kind: file}";
    const CONDITION: &str = "satisfied_when: [{type: execution, command: test -f out}]";

    fn registry(template_fields: &str) -> Registry {
        let project = TempDir::new().unwrap();
        let templates = project.path().join(".bivvy/templates/steps");
        fs::create_dir_all(&templates).unwrap();
        let template = format!(
            "name: demo\ndescription: Demo\ncategory: project\nstep: {{command: make, {template_fields}}}\n"
        );
        fs::write(templates.join("demo.yml"), template).unwrap();
        Registry::new(Some(project.path())).unwrap()
    }

    fn messages(rule: &dyn LintRule, step_fields: &str) -> Vec<String> {
        let step = format!("steps:\n  build: {{template: demo, {step_fields}}}\n");
        let config: BivvyConfig = serde_yaml::from_str(&step).unwrap();
        let diagnostics = rule.check(&config).into_iter();
        diagnostics
            .map(|diagnostic| {
                assert_eq!(diagnostic.severity, Severity::Warning);
                diagnostic.message
            })
            .collect()
    }

    fn kept(place: &str, field: &str) -> String {
        format!("{place} replaces the command of template 'demo' but keeps the template's {field}, which may not match your command. If it doesn't, set {field} for what your command produces")
    }

    fn unused_check(place: &str) -> String {
        format!("{place} sets a check, but template 'demo' decides with satisfied_when, so the check is never used. Set satisfied_when too, or clear it with satisfied_when: []")
    }

    #[test]
    fn command_without_checks_is_reported_when_the_template_checks_for_an_output() {
        for (template, field) in [(OUTPUT_CHECK, "checks"), (CONDITION, "satisfied_when")] {
            let rule = TemplateCommandOverrideRule::new(registry(template));
            assert_eq!(
                messages(&rule, "command: make release"),
                [kept("Step 'build'", field)]
            );
            assert_eq!(
                messages(&rule, "environments: {ci: {command: make release}}"),
                [kept("Step 'build' environment 'ci'", field)]
            );
        }
    }

    #[test]
    fn command_that_the_checks_still_fit_is_not_reported() {
        let rule = TemplateCommandOverrideRule::new(registry(OUTPUT_CHECK));
        for fields in [
            "title: Build",
            "command: make release, check: {type: presence, target: a.txt}",
            "command: make release, checks: []",
            "command: make release, satisfied_when: [{type: presence, target: a.txt}]",
            "environments: {ci: {command: make release, check: {type: presence, target: a.txt}}}",
            "checks: [], environments: {ci: {command: make release}}",
        ] {
            assert!(messages(&rule, fields).is_empty(), "{fields}");
        }
        for template in ["env: {A: b}", "check: {type: change, target: .}"] {
            let rule = TemplateCommandOverrideRule::new(registry(template));
            assert!(
                messages(&rule, "command: make release").is_empty(),
                "{template}"
            );
        }
    }

    #[test]
    fn check_hidden_by_the_template_condition_is_reported() {
        let rule = UnusedTemplateCheckRule::new(registry(CONDITION));
        for fields in [
            "check: {type: presence, target: a.txt}",
            "checks: [{type: presence, target: a.txt}]",
        ] {
            assert_eq!(messages(&rule, fields), [unused_check("Step 'build'")]);
        }
        assert_eq!(
            messages(
                &rule,
                "environments: {ci: {check: {type: presence, target: a.txt}}}"
            ),
            [unused_check("Step 'build' environment 'ci'")]
        );
    }

    #[test]
    fn check_that_decides_is_not_reported() {
        let rule = UnusedTemplateCheckRule::new(registry(CONDITION));
        for fields in [
            "title: Build",
            "checks: []",
            "check: {type: presence, target: a.txt}, satisfied_when: []",
        ] {
            assert!(messages(&rule, fields).is_empty(), "{fields}");
        }
        let rule = UnusedTemplateCheckRule::new(registry(OUTPUT_CHECK));
        assert!(messages(&rule, "check: {type: presence, target: a.txt}").is_empty());
    }
}
