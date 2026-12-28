//! Validates change checks whose target is the project folder.

use std::path::Path;

use crate::checks::change_target::unusable_settings;

use super::{BivvyConfig, Check, SatisfactionCondition, StateValidationIssue, StepConfig};

/// Find change checks on the project folder with settings that can't apply to it.
///
/// Such a check compares the step's own inputs with its last run in this folder, so
/// it has no other baseline, workflow scope or size limit.
pub fn collect_change_check_errors(
    config: &BivvyConfig,
    project_root: &Path,
) -> Vec<StateValidationIssue> {
    let mut steps: Vec<_> = config.steps.iter().collect();
    steps.sort_by_key(|(name, _)| *name);
    steps
        .into_iter()
        .flat_map(|(name, step)| {
            written_checks(step)
                .into_iter()
                .flat_map(move |(place, check)| {
                    check.change_checks().into_iter().filter_map(move |change| {
                        let unusable = unusable_settings(change, project_root);
                        (!unusable.is_empty()).then(|| StateValidationIssue {
                            message: format!(
                                "Step '{name}' {place} compares the step's own inputs with its last run in this folder (target '.'), so it can't use {}",
                                unusable.join(", ")
                            ),
                            step: Some(name.clone()),
                            workflow: None,
                        })
                    })
                })
        })
        .collect()
}

/// Return every check written in `step`, each with the field it is written in.
pub(crate) fn written_checks(step: &StepConfig) -> Vec<(String, &Check)> {
    let execution = &step.execution;
    let mut written = Vec::new();
    written.extend(
        execution
            .check
            .iter()
            .map(|check| ("check".to_string(), check)),
    );
    written.extend(numbered(
        "checks",
        execution.checks.iter().flatten().map(Some),
    ));
    written.extend(
        execution
            .precondition
            .iter()
            .map(|check| ("precondition".to_string(), check)),
    );
    let conditions = step
        .satisfied_when
        .iter()
        .flatten()
        .map(|condition| match condition {
            SatisfactionCondition::Check(check) => Some(check),
            SatisfactionCondition::Ref { .. } => None,
        });
    written.extend(numbered("satisfied_when", conditions));

    let mut environments: Vec<_> = step.scoping.environments.iter().collect();
    environments.sort_by_key(|(name, _)| *name);
    for (environment, settings) in environments {
        for (field, check) in [
            ("check", &settings.check),
            ("precondition", &settings.precondition),
        ] {
            written.extend(
                check
                    .iter()
                    .map(|check| (format!("environment '{environment}' {field}"), check)),
            );
        }
    }
    written
}

fn numbered<'c>(
    field: &'static str,
    checks: impl Iterator<Item = Option<&'c Check>>,
) -> impl Iterator<Item = (String, &'c Check)> {
    checks
        .enumerate()
        .filter_map(move |(index, check)| Some((format!("{field}[{index}]"), check?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REASON: &str = "compares the step's own inputs with its last run in this folder (target '.'), so it can't use";

    fn messages(step: &str) -> Vec<String> {
        let config: BivvyConfig =
            serde_yaml::from_str(&format!("steps:\n  build: {{command: make, {step}}}\n")).unwrap();
        collect_change_check_errors(&config, Path::new("/work/app"))
            .into_iter()
            .map(|issue| {
                assert_eq!(issue.step.as_deref(), Some("build"));
                issue.message
            })
            .collect()
    }

    #[test]
    fn every_place_a_check_can_be_written_is_validated() {
        let check = "{type: change, target: ., baseline_git: main}";
        for (step, place) in [
            (format!("check: {check}"), "check"),
            (
                format!("checks: [{{type: change, target: .}}, {check}]"),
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
            (
                format!("environments: {{ci: {{precondition: {check}}}}}"),
                "environment 'ci' precondition",
            ),
        ] {
            assert_eq!(
                messages(&step),
                [format!("Step 'build' {place} {REASON} baseline_git")],
                "{step}"
            );
        }
    }

    #[test]
    fn every_unusable_setting_is_named_for_each_spelling() {
        for target in [".", "./", "/work/app"] {
            let step = format!(
                "check: {{type: change, target: {target}, baseline: first_run, scope: workflow}}"
            );
            assert_eq!(
                messages(&step),
                [format!("Step 'build' check {REASON} baseline, scope")]
            );
        }
    }

    #[test]
    fn usable_settings_and_other_targets_are_accepted() {
        for check in [
            "{type: change, target: .}",
            "{type: change, target: ., on_change: require, require_step: deps}",
            "{type: change, target: ., baseline: each_run, scope: project}",
            "{type: change, target: src, baseline: first_run}",
            "{type: change, target: package-lock.json, baseline_git: main}",
        ] {
            assert!(messages(&format!("check: {check}")).is_empty(), "{check}");
        }
    }
}
