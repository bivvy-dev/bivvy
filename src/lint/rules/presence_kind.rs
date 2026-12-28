//! Warns about presence checks that look for a program because their target has no path.

use crate::checks::presence::looks_like_path;
use crate::checks::Check;
use crate::config::change_checks::written_checks;
use crate::config::BivvyConfig;
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Rule that finds presence targets that could be meant as a file or as a program.
///
/// Without a `kind`, a target with no `/` or `.` is the name of a program, so
/// `target: node_modules` never finds the folder.
pub struct PresenceKindRule;

impl LintRule for PresenceKindRule {
    fn id(&self) -> RuleId {
        RuleId::new("presence-kind")
    }

    fn name(&self) -> &str {
        "Presence Kind"
    }

    fn description(&self) -> &str {
        "Ensures presence checks say whether a plain name is a file or a program"
    }

    fn default_severity(&self) -> Severity {
        Severity::Warning
    }

    fn checks_template_fields(&self) -> bool {
        true
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        let mut steps: Vec<_> = config.steps.iter().collect();
        steps.sort_by_key(|(name, _)| *name);
        steps
            .into_iter()
            .flat_map(|(name, step)| {
                written_checks(step).into_iter().flat_map(move |(place, check)| {
                    plain_targets(check).into_iter().map(move |target| {
                        LintDiagnostic::new(
                            self.id(),
                            self.default_severity(),
                            format!("Step '{name}' {place} looks for a program called '{target}'. Add kind: file if it is a file or folder, or kind: binary if it is a program"),
                        )
                    })
                })
            })
            .collect()
    }
}

fn plain_targets(check: &Check) -> Vec<&str> {
    match check {
        Check::Presence {
            target: Some(target),
            kind: None,
            command: None,
            ..
        } if !looks_like_path(target) => vec![target],
        Check::All { checks, .. } | Check::Any { checks, .. } => {
            checks.iter().flat_map(plain_targets).collect()
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(step: &str) -> Vec<String> {
        let config: BivvyConfig =
            serde_yaml::from_str(&format!("steps:\n  deps: {{command: make, {step}}}\n")).unwrap();
        PresenceKindRule
            .check(&config)
            .into_iter()
            .map(|diagnostic| {
                assert_eq!(diagnostic.severity, Severity::Warning);
                diagnostic.message
            })
            .collect()
    }

    fn warning(place: &str) -> String {
        format!("Step 'deps' {place} looks for a program called 'node_modules'. Add kind: file if it is a file or folder, or kind: binary if it is a program")
    }

    #[test]
    fn bare_presence_target_without_kind_is_reported() {
        let check = "{type: presence, target: node_modules}";
        for (step, place) in [
            (format!("check: {check}"), "check"),
            (
                format!("checks: [{{type: presence, target: a.txt}}, {check}]"),
                "checks[1]",
            ),
            (format!("precondition: {check}"), "precondition"),
            (
                format!("satisfied_when: [{{ref: other}}, {check}]"),
                "satisfied_when[1]",
            ),
            (
                format!("check: {{type: any, checks: [{{type: all, checks: [{check}]}}]}}"),
                "check",
            ),
            (
                format!("environments: {{ci: {{check: {check}}}}}"),
                "environment 'ci' check",
            ),
        ] {
            assert_eq!(messages(&step), [warning(place)], "{step}");
        }
    }

    #[test]
    fn clear_presence_targets_are_not_reported() {
        for check in [
            "{type: presence, target: node_modules, kind: file}",
            "{type: presence, target: terraform, kind: binary}",
            "{type: presence, target: ./node_modules}",
            "{type: presence, target: vendor/bundle}",
            "{type: presence, target: .env}",
            "{type: presence, target: ~}",
            "{type: presence, command: test -d node_modules}",
            "{type: execution, command: node_modules}",
        ] {
            assert!(messages(&format!("check: {check}")).is_empty(), "{check}");
        }
    }
}
