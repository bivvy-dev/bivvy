//! Requirement validation rules.
//!
//! These rules validate `requires` declarations on steps against the
//! requirement registry to catch misconfigured or unknown requirements early.

use std::collections::HashSet;

use crate::config::BivvyConfig;
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};
use crate::registry::Registry;
use crate::requirements::install_command::template_installs;
use crate::requirements::registry::{RequirementCheck, RequirementRegistry};

/// Detects `requires` entries that reference unknown requirements.
///
/// A requirement is "known" if it exists in the built-in registry or
/// has been defined as a custom requirement in the config.
pub struct UnknownRequirementRule {
    registry: RequirementRegistry,
}

impl UnknownRequirementRule {
    /// Create a new rule with the given requirement registry.
    pub fn new(registry: RequirementRegistry) -> Self {
        Self { registry }
    }
}

impl LintRule for UnknownRequirementRule {
    fn id(&self) -> RuleId {
        RuleId::new("unknown-requirement")
    }

    fn name(&self) -> &str {
        "Unknown Requirement"
    }

    fn description(&self) -> &str {
        "Ensures all requires entries reference known requirements"
    }

    fn default_severity(&self) -> Severity {
        Severity::Warning
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut diagnostics = Vec::new();
        let known: HashSet<&str> = self.registry.known_names().into_iter().collect();

        for (step_name, step_config) in &config.steps {
            for req in &step_config.requires {
                if !known.contains(req.as_str()) {
                    diagnostics.push(
                        LintDiagnostic::new(
                            self.id(),
                            self.default_severity(),
                            format!(
                                "Step '{}' requires unknown requirement '{}'",
                                step_name, req
                            ),
                        )
                        .with_suggestion(format!(
                            "Define '{}' in the requirements section or use a built-in name",
                            req
                        )),
                    );
                }
            }
        }

        diagnostics
    }
}

/// Detects circular dependencies in the requirement dependency chain.
///
/// For example, if requirement A depends on B and B depends on A,
/// this rule will flag the cycle.
pub struct CircularRequirementDepRule {
    registry: RequirementRegistry,
}

impl CircularRequirementDepRule {
    /// Create a new rule with the given requirement registry.
    pub fn new(registry: RequirementRegistry) -> Self {
        Self { registry }
    }
}

impl LintRule for CircularRequirementDepRule {
    fn id(&self) -> RuleId {
        RuleId::new("circular-requirement-dep")
    }

    fn name(&self) -> &str {
        "Circular Requirement Dependency"
    }

    fn description(&self) -> &str {
        "Detects circular dependencies in requirement chains"
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut diagnostics = Vec::new();
        let mut checked = HashSet::new();

        let mut all_reqs = HashSet::new();
        for step_config in config.steps.values() {
            for req in &step_config.requires {
                all_reqs.insert(req.as_str());
            }
        }

        for req_name in all_reqs {
            if checked.contains(req_name) {
                continue;
            }
            if let Some(cycle) = self.detect_cycle(req_name) {
                diagnostics.push(LintDiagnostic::new(
                    self.id(),
                    self.default_severity(),
                    format!("Circular requirement dependency: {}", cycle),
                ));
            }
            checked.insert(req_name);
        }

        diagnostics
    }
}

impl CircularRequirementDepRule {
    fn detect_cycle(&self, start: &str) -> Option<String> {
        let mut path = vec![start.to_string()];
        let mut visited = HashSet::new();
        visited.insert(start.to_string());

        self.walk_deps(start, &mut path, &mut visited)
    }

    fn walk_deps(
        &self,
        current: &str,
        path: &mut Vec<String>,
        visited: &mut HashSet<String>,
    ) -> Option<String> {
        if let Some(req) = self.registry.get(current) {
            for dep in &req.depends_on {
                if !visited.insert(dep.clone()) {
                    path.push(dep.clone());
                    return Some(path.join(" -> "));
                }
                path.push(dep.clone());
                if let Some(cycle) = self.walk_deps(dep, path, visited) {
                    return Some(cycle);
                }
                path.pop();
            }
        }
        None
    }
}

/// Warns when a requirement has no install_template defined.
///
/// Without an install template, bivvy cannot offer to auto-install
/// the missing requirement.
pub struct InstallTemplateMissingRule {
    registry: RequirementRegistry,
}

impl InstallTemplateMissingRule {
    /// Create a new rule with the given requirement registry.
    pub fn new(registry: RequirementRegistry) -> Self {
        Self { registry }
    }
}

impl LintRule for InstallTemplateMissingRule {
    fn id(&self) -> RuleId {
        RuleId::new("install-template-missing")
    }

    fn name(&self) -> &str {
        "Install Template Missing"
    }

    fn description(&self) -> &str {
        "Warns when a requirement has no install template"
    }

    fn default_severity(&self) -> Severity {
        Severity::Hint
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut diagnostics = Vec::new();
        let mut checked = HashSet::new();

        for step_config in config.steps.values() {
            for req_name in &step_config.requires {
                if !checked.insert(req_name.clone()) {
                    continue;
                }
                if let Some(req) = self.registry.get(req_name) {
                    if req.install_template.is_none()
                        && !is_service_requirement(req)
                        && self.registry.install_command(req_name).is_none()
                    {
                        diagnostics.push(
                            LintDiagnostic::new(
                                self.id(),
                                self.default_severity(),
                                format!("Requirement '{}' has no install template", req_name),
                            )
                            .with_suggestion(format!(
                                "Add an install_command or install_template to the '{}' requirement definition",
                                req_name
                            )),
                        );
                    }
                }
            }
        }

        diagnostics
    }
}

/// Warns when the install template of a custom requirement can't install its tool.
///
/// Such a requirement used to be installed by running its `install_hint`, which
/// bivvy only shows now.
pub struct UnusableInstallTemplateRule {
    requirements: RequirementRegistry,
    templates: Registry,
}

impl UnusableInstallTemplateRule {
    /// Create a new rule with the given requirements and templates.
    pub fn new(requirements: RequirementRegistry, templates: Registry) -> Self {
        Self {
            requirements,
            templates,
        }
    }

    fn problem(&self, name: &str) -> Option<String> {
        let requirement = self.requirements.get(name)?;
        let template = requirement.install_template.as_deref()?;
        if self.requirements.install_command(name).is_some() {
            return None;
        }
        let problem = if !self.templates.has(template) {
            "doesn't exist"
        } else if !template_installs(template, requirement) {
            "doesn't install it"
        } else {
            return None;
        };
        Some(format!(
            "Requirement '{name}' has an install template that {problem}: '{template}'"
        ))
    }
}

impl LintRule for UnusableInstallTemplateRule {
    fn id(&self) -> RuleId {
        RuleId::new("unusable-install-template")
    }

    fn name(&self) -> &str {
        "Unusable Install Template"
    }

    fn description(&self) -> &str {
        "Warns when the install template of a custom requirement can't install its tool"
    }

    fn default_severity(&self) -> Severity {
        Severity::Warning
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut names: Vec<&String> = config.requirements.keys().collect();
        names.sort();
        names
            .into_iter()
            .filter_map(|name| {
                let problem = self.problem(name)?;
                Some(
                    LintDiagnostic::new(self.id(), self.default_severity(), problem)
                        .with_suggestion(format!(
                            "Set install_command for '{name}'. Bivvy only shows install_hint and never runs it"
                        )),
                )
            })
            .collect()
    }
}

/// Warns when a requirement that checks a service has an install command.
///
/// Bivvy installs missing programs. It never installs a service that can't be reached.
pub struct UnusedInstallCommandRule {
    requirements: RequirementRegistry,
}

impl UnusedInstallCommandRule {
    /// Create a new rule with the given requirements.
    pub fn new(requirements: RequirementRegistry) -> Self {
        Self { requirements }
    }
}

impl LintRule for UnusedInstallCommandRule {
    fn id(&self) -> RuleId {
        RuleId::new("unused-install-command")
    }

    fn name(&self) -> &str {
        "Unused Install Command"
    }

    fn description(&self) -> &str {
        "Warns when a requirement that checks a service has an install command"
    }

    fn default_severity(&self) -> Severity {
        Severity::Warning
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut names: Vec<&String> = config.requirements.keys().collect();
        names.sort();
        names
            .into_iter()
            .filter(|name| {
                self.requirements.install_command(name).is_some()
                    && self
                        .requirements
                        .get(name)
                        .is_some_and(is_service_requirement)
            })
            .map(|name| {
                LintDiagnostic::new(
                    self.id(),
                    self.default_severity(),
                    format!(
                        "Requirement '{name}' checks a service, so its install_command is never used"
                    ),
                )
                .with_suggestion("Add a requirement that checks for the program with 'command_succeeds', and move the install_command there")
            })
            .collect()
    }
}

/// Warns when a service requirement has no install_hint.
///
/// Service requirements (those using ServiceReachable checks) should
/// have an install_hint so users know how to start or install the service.
pub struct ServiceRequirementWithoutHintRule {
    registry: RequirementRegistry,
}

impl ServiceRequirementWithoutHintRule {
    /// Create a new rule with the given requirement registry.
    pub fn new(registry: RequirementRegistry) -> Self {
        Self { registry }
    }
}

impl LintRule for ServiceRequirementWithoutHintRule {
    fn id(&self) -> RuleId {
        RuleId::new("service-requirement-without-hint")
    }

    fn name(&self) -> &str {
        "Service Requirement Without Hint"
    }

    fn description(&self) -> &str {
        "Warns when a service requirement has no install hint"
    }

    fn default_severity(&self) -> Severity {
        Severity::Warning
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut diagnostics = Vec::new();
        let mut checked = HashSet::new();

        for step_config in config.steps.values() {
            for req_name in &step_config.requires {
                if !checked.insert(req_name.clone()) {
                    continue;
                }
                if let Some(req) = self.registry.get(req_name) {
                    if is_service_requirement(req) && req.install_hint.is_none() {
                        diagnostics.push(
                            LintDiagnostic::new(
                                self.id(),
                                self.default_severity(),
                                format!(
                                    "Service requirement '{}' has no install hint",
                                    req_name
                                ),
                            )
                            .with_suggestion(format!(
                                "Add an install_hint to the '{}' requirement to help users start the service",
                                req_name
                            )),
                        );
                    }
                }
            }
        }

        diagnostics
    }
}

/// Check if a requirement uses service-type checks.
fn is_service_requirement(req: &crate::requirements::registry::Requirement) -> bool {
    req.checks.iter().any(is_service_check)
}

fn is_service_check(check: &RequirementCheck) -> bool {
    match check {
        RequirementCheck::ServiceReachable(_) => true,
        RequirementCheck::Any(checks) => checks.iter().any(is_service_check),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CustomRequirement, CustomRequirementCheck, ExecutionConfig, StepConfig};
    use std::collections::HashMap;

    fn make_registry() -> RequirementRegistry {
        RequirementRegistry::new()
    }

    fn make_registry_with_custom(
        custom: HashMap<String, CustomRequirement>,
    ) -> RequirementRegistry {
        RequirementRegistry::new().with_custom(&custom)
    }

    #[test]
    fn unknown_requirement_detects_unknown() {
        let registry = make_registry();
        let rule = UnknownRequirementRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["nonexistent-tool-xyz".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].message.contains("nonexistent-tool-xyz"));
        assert!(diagnostics[0].suggestion.is_some());
    }

    #[test]
    fn unknown_requirement_passes_with_builtin() {
        let registry = make_registry();
        let rule = UnknownRequirementRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["ruby".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn unknown_requirement_passes_with_custom() {
        let mut custom = HashMap::new();
        custom.insert(
            "my-tool".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::CommandSucceeds {
                    command: "my-tool --version".to_string(),
                },
                install_command: None,
                install_template: None,
                install_hint: None,
            },
        );
        let registry = make_registry_with_custom(custom);
        let rule = UnknownRequirementRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["my-tool".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn unknown_requirement_no_requires_no_diagnostics() {
        let registry = make_registry();
        let rule = UnknownRequirementRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn unknown_requirement_multiple_unknowns() {
        let registry = make_registry();
        let rule = UnknownRequirementRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["foo".to_string(), "bar".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert_eq!(diagnostics.len(), 2);
    }

    #[test]
    fn circular_dep_no_cycles_in_builtins() {
        let registry = make_registry();
        let rule = CircularRequirementDepRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["ruby".to_string(), "node".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn circular_dep_no_requires_no_diagnostics() {
        let registry = make_registry();
        let rule = CircularRequirementDepRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn circular_dep_unknown_requirement_no_crash() {
        let registry = make_registry();
        let rule = CircularRequirementDepRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["unknown-thing".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn install_template_missing_passes_for_builtins() {
        let registry = make_registry();
        let rule = InstallTemplateMissingRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["ruby".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn install_template_missing_warns_for_custom_without_template() {
        let mut custom = HashMap::new();
        custom.insert(
            "my-tool".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::CommandSucceeds {
                    command: "my-tool --version".to_string(),
                },
                install_command: None,
                install_template: None,
                install_hint: Some("Install my-tool manually".to_string()),
            },
        );
        let registry = make_registry_with_custom(custom);
        let rule = InstallTemplateMissingRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["my-tool".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].message.contains("my-tool"));
        assert_eq!(diagnostics[0].severity, Severity::Hint);
    }

    fn config_requiring(tool: &str, requirement: &str) -> BivvyConfig {
        serde_yaml::from_str(&format!(
            "requirements: {{{tool}: {{check: {{type: command_succeeds, command: {tool} --version}}, {requirement}}}}}\nsteps: {{build: {{command: make, requires: [{tool}]}}}}"
        ))
        .unwrap()
    }

    fn install_diagnostics(config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let registry = || RequirementRegistry::new().with_custom(&config.requirements);
        let mut diagnostics = InstallTemplateMissingRule::new(registry()).check(config);
        diagnostics.extend(
            UnusableInstallTemplateRule::new(registry(), Registry::new(None).unwrap())
                .check(config),
        );
        diagnostics
    }

    #[test]
    fn lint_does_not_ask_for_an_installer_of_a_service() {
        let config: BivvyConfig = serde_yaml::from_str(
            "requirements: {mail: {check: {type: service_reachable, command: nc -z localhost 1025}, install_hint: Start mail}}\nsteps: {build: {command: make, requires: [mail]}}",
        )
        .unwrap();

        assert!(install_diagnostics(&config).is_empty());
    }

    #[test]
    fn lint_accepts_install_command_without_a_template() {
        for requirement in [
            "install_command: get graphviz",
            "install_command: get graphviz, install_hint: Get graphviz",
            "install_command: get graphviz, install_template: brew-install",
        ] {
            let diagnostics = install_diagnostics(&config_requiring("graphviz", requirement));

            assert!(diagnostics.is_empty(), "{requirement}: {diagnostics:?}");
        }
    }

    #[test]
    fn lint_suggests_an_install_command_when_there_is_no_installer() {
        let config = config_requiring("graphviz", "install_hint: get graphviz");

        let diagnostics = install_diagnostics(&config);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].suggestion.as_deref(),
            Some("Add an install_command or install_template to the 'graphviz' requirement definition")
        );
    }

    #[test]
    fn lint_explains_the_migration_of_a_template_that_can_not_install_the_tool() {
        for (template, problem) in [
            (
                "brew-install",
                "Requirement 'graphviz' has an install template that doesn't install it: 'brew-install'",
            ),
            (
                "no-such-template",
                "Requirement 'graphviz' has an install template that doesn't exist: 'no-such-template'",
            ),
        ] {
            let config = config_requiring(
                "graphviz",
                &format!("install_template: {template}, install_hint: get graphviz"),
            );

            let diagnostics = install_diagnostics(&config);

            assert_eq!(diagnostics.len(), 1, "{template}");
            assert_eq!(diagnostics[0].rule_id, RuleId::new("unusable-install-template"));
            assert_eq!(diagnostics[0].severity, Severity::Warning);
            assert_eq!(diagnostics[0].message, problem);
            assert_eq!(
                diagnostics[0].suggestion.as_deref(),
                Some("Set install_command for 'graphviz'. Bivvy only shows install_hint and never runs it")
            );
        }
    }

    #[test]
    fn lint_explains_the_migration_when_only_the_first_word_of_the_check_matches() {
        let config: BivvyConfig = serde_yaml::from_str(
            r#"
requirements:
  libvips: {check: {type: command_succeeds, command: brew list vips}, install_template: brew-install, install_hint: get vips}
  nextest: {check: {type: command_succeeds, command: cargo nextest --version}, install_template: rust-install}
steps:
  build: {command: make, requires: [libvips, nextest]}
"#,
        )
        .unwrap();

        let messages: Vec<String> = install_diagnostics(&config)
            .into_iter()
            .map(|diagnostic| diagnostic.message)
            .collect();

        assert_eq!(
            messages,
            [
                "Requirement 'libvips' has an install template that doesn't install it: 'brew-install'",
                "Requirement 'nextest' has an install template that doesn't install it: 'rust-install'"
            ]
        );
    }

    #[test]
    fn lint_says_that_the_install_command_of_a_service_is_not_used() {
        let config: BivvyConfig = serde_yaml::from_str(
            r#"
requirements:
  search: {check: {type: service_reachable, command: search ping}, install_command: get search, install_hint: Start search}
  tool: {check: {type: command_succeeds, command: tool --version}, install_command: get tool}
"#,
        )
        .unwrap();
        let requirements = RequirementRegistry::new().with_custom(&config.requirements);

        let diagnostics = UnusedInstallCommandRule::new(requirements).check(&config);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].rule_id,
            RuleId::new("unused-install-command")
        );
        assert_eq!(diagnostics[0].severity, Severity::Warning);
        assert_eq!(
            diagnostics[0].message,
            "Requirement 'search' checks a service, so its install_command is never used"
        );
        assert_eq!(
            diagnostics[0].suggestion.as_deref(),
            Some("Add a requirement that checks for the program with 'command_succeeds', and move the install_command there")
        );
    }

    #[test]
    fn lint_accepts_a_template_that_installs_the_tool() {
        for tool in ["ruby", "node"] {
            let config = config_requiring(tool, &format!("install_template: mise-{tool}"));

            let diagnostics = install_diagnostics(&config);

            assert!(diagnostics.is_empty(), "{tool}: {diagnostics:?}");
        }
    }

    #[test]
    fn install_template_missing_no_duplicate_for_same_requirement() {
        let mut custom = HashMap::new();
        custom.insert(
            "my-tool".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::CommandSucceeds {
                    command: "my-tool --version".to_string(),
                },
                install_command: None,
                install_template: None,
                install_hint: None,
            },
        );
        let registry = make_registry_with_custom(custom);
        let rule = InstallTemplateMissingRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "step_a".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo a".to_string()),
                    ..Default::default()
                },
                requires: vec!["my-tool".to_string()],
                ..Default::default()
            },
        );
        steps.insert(
            "step_b".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo b".to_string()),
                    ..Default::default()
                },
                requires: vec!["my-tool".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert_eq!(diagnostics.len(), 1);
    }

    #[test]
    fn install_template_missing_no_requires_no_diagnostics() {
        let registry = make_registry();
        let rule = InstallTemplateMissingRule::new(registry);

        let config = BivvyConfig::default();
        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn service_without_hint_passes_for_builtins() {
        let registry = make_registry();
        let rule = ServiceRequirementWithoutHintRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["postgres-server".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn service_without_hint_warns_for_custom_service() {
        let mut custom = HashMap::new();
        custom.insert(
            "my-service".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::ServiceReachable {
                    command: "my-service-check".to_string(),
                },
                install_command: None,
                install_template: None,
                install_hint: None,
            },
        );
        let registry = make_registry_with_custom(custom);
        let rule = ServiceRequirementWithoutHintRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["my-service".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].message.contains("my-service"));
    }

    #[test]
    fn service_without_hint_passes_for_non_service() {
        let mut custom = HashMap::new();
        custom.insert(
            "my-tool".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::CommandSucceeds {
                    command: "my-tool --version".to_string(),
                },
                install_command: None,
                install_template: None,
                install_hint: None,
            },
        );
        let registry = make_registry_with_custom(custom);
        let rule = ServiceRequirementWithoutHintRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["my-tool".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn service_without_hint_passes_when_hint_provided() {
        let mut custom = HashMap::new();
        custom.insert(
            "my-service".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::ServiceReachable {
                    command: "my-service-check".to_string(),
                },
                install_command: None,
                install_template: None,
                install_hint: Some("Start with: my-service start".to_string()),
            },
        );
        let registry = make_registry_with_custom(custom);
        let rule = ServiceRequirementWithoutHintRule::new(registry);

        let mut steps = HashMap::new();
        steps.insert(
            "test".to_string(),
            StepConfig {
                execution: ExecutionConfig {
                    command: Some("echo test".to_string()),
                    ..Default::default()
                },
                requires: vec!["my-service".to_string()],
                ..Default::default()
            },
        );
        let config = BivvyConfig {
            steps,
            ..Default::default()
        };

        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn service_without_hint_no_requires_no_diagnostics() {
        let registry = make_registry();
        let rule = ServiceRequirementWithoutHintRule::new(registry);

        let config = BivvyConfig::default();
        let diagnostics = rule.check(&config);
        assert!(diagnostics.is_empty());
    }
}
