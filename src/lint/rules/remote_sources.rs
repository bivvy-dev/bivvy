//! Reports remote URL settings that Bivvy would refuse before downloading.

use crate::config::{collect_remote_source_issues, BivvyConfig, RemoteSourceProblem};
use crate::lint::{LintDiagnostic, LintRule, RuleId, Severity};

/// Rule that reports one kind of remote URL problem.
pub struct RemoteSourceRule {
    problem: RemoteSourceProblem,
}

impl RemoteSourceRule {
    /// Create the rule for one kind of problem.
    pub fn new(problem: RemoteSourceProblem) -> Self {
        Self { problem }
    }
}

impl LintRule for RemoteSourceRule {
    fn id(&self) -> RuleId {
        RuleId::new(self.problem.rule_id())
    }

    fn name(&self) -> &str {
        match self.problem {
            RemoteSourceProblem::InvalidScript => "Invalid Script",
            RemoteSourceProblem::InvalidExtendsUrl => "Invalid Extends URL",
            RemoteSourceProblem::InsecureAuthUrl => "Insecure Auth URL",
            RemoteSourceProblem::InvalidAuth => "Invalid Auth",
        }
    }

    fn description(&self) -> &str {
        match self.problem {
            RemoteSourceProblem::InvalidScript => {
                "Script keys must be safe relative paths, and script URLs must be HTTP or HTTPS and must not point at addresses Bivvy refuses to download from"
            }
            RemoteSourceProblem::InvalidExtendsUrl => {
                "Extends URLs must be HTTP or HTTPS and must not point at cloud metadata addresses"
            }
            RemoteSourceProblem::InsecureAuthUrl => {
                "Script, extends and HTTP template source URLs with auth settings must use HTTPS so tokens are never sent in plain text"
            }
            RemoteSourceProblem::InvalidAuth => {
                "Auth settings must name a token environment variable"
            }
        }
    }

    fn default_severity(&self) -> Severity {
        Severity::Error
    }

    fn check(&self, config: &BivvyConfig) -> Vec<LintDiagnostic> {
        collect_remote_source_issues(config)
            .into_iter()
            .filter(|issue| issue.problem == self.problem)
            .map(|issue| LintDiagnostic::new(self.id(), Severity::Error, issue.message))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_all(config: &BivvyConfig) -> Vec<LintDiagnostic> {
        RemoteSourceProblem::ALL
            .into_iter()
            .flat_map(|problem| RemoteSourceRule::new(problem).check(config))
            .collect()
    }

    #[test]
    fn script_auth_over_plain_http_reports_once_under_insecure_auth_url() {
        let config: BivvyConfig = serde_yaml::from_str(
            r#"
scripts:
  gate.sh:
    url: http://example.com/gate.sh
    auth:
      type: bearer
      token_env: GITHUB_TOKEN
"#,
        )
        .unwrap();

        let diagnostics = check_all(&config);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, RuleId::new("insecure-auth-url"));
        assert_eq!(diagnostics[0].severity, Severity::Error);
        assert_eq!(
            diagnostics[0].message,
            "Script 'gate.sh': Refusing to send auth headers over insecure HTTP: http://example.com/gate.sh. Use HTTPS instead"
        );
    }

    #[test]
    fn each_rule_keeps_only_its_own_problem() {
        let config: BivvyConfig = serde_yaml::from_str(
            r#"
extends:
  - url: ftp://example.com/base.yml
scripts:
  "../escape.sh":
    url: https://example.com/gate.sh
template_sources:
  - url: https://example.com/templates.yml
    auth:
      type: bearer
      token_env: ""
"#,
        )
        .unwrap();

        let ids: Vec<String> = check_all(&config)
            .into_iter()
            .map(|d| d.rule_id.0)
            .collect();

        assert_eq!(
            ids,
            vec!["invalid-script", "invalid-extends-url", "invalid-auth"]
        );
    }

    #[test]
    fn clean_config_reports_nothing() {
        assert!(check_all(&BivvyConfig::default()).is_empty());
    }

    #[test]
    fn rules_describe_themselves_as_errors() {
        for problem in RemoteSourceProblem::ALL {
            let rule = RemoteSourceRule::new(problem);
            assert_eq!(rule.id(), RuleId::new(problem.rule_id()));
            assert_eq!(rule.default_severity(), Severity::Error);
            assert!(!rule.name().is_empty());
            assert!(!rule.description().is_empty());
        }
    }
}
