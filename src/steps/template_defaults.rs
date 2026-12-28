//! Fills in what a project step leaves unset with the values of its template.

use std::collections::{HashMap, HashSet};

use crate::config::{BivvyConfig, StepConfig};
use crate::registry::template::TemplateStep;
use crate::registry::Registry;

/// Return `step` with every field it leaves unset taken from `template`.
///
/// An empty list and `false` are values, so they replace the template's value. `check`
/// and `checks` are two forms of one setting: a step that sets either one, itself or
/// for `environment`, takes neither from the template.
///
/// ```
/// use bivvy::config::StepConfig;
/// use bivvy::registry::template::TemplateStep;
/// use bivvy::steps::template_defaults::with_template_defaults;
///
/// let template: TemplateStep =
///     serde_yaml::from_str("{command: make, force: true, input_files: [src/**]}").unwrap();
/// let step: StepConfig = serde_yaml::from_str("{input_files: []}").unwrap();
///
/// let filled = with_template_defaults(&step, &template, None);
/// assert_eq!(filled.execution.command.as_deref(), Some("make"));
/// assert_eq!(filled.behavior.force, Some(true));
/// assert_eq!(filled.execution.input_files, Some(vec![]));
/// ```
pub fn with_template_defaults(
    step: &StepConfig,
    template: &TemplateStep,
    environment: Option<&str>,
) -> StepConfig {
    let mut filled = step.clone();
    fill(&mut filled.title, &template.title);
    fill(&mut filled.description, &template.description);
    fill(&mut filled.satisfied_when, &template.satisfied_when);
    fill(&mut filled.requires_passed, &template.requires_passed);
    filled.requires = merge_requires(&template.requires, &step.requires);
    filled.env_vars.env = merge_env(&template.env, &step.env_vars.env);

    let execution = &mut filled.execution;
    fill(&mut execution.command, &template.command);
    fill(&mut execution.precondition, &template.precondition);
    fill(&mut execution.input_files, &template.input_files);
    fill(&mut execution.result_key, &template.result_key);
    if !sets_check(step, environment) {
        execution.check = template.check.clone();
        execution.checks = template.checks.clone();
    }

    fill(&mut filled.behavior.force, &template.force);
    fill(&mut filled.behavior.rerun_window, &template.rerun_window);
    filled
}

/// Return `config` with every templated step filled in from its template in `registry`.
///
/// Steps whose template is not in `registry` are left as they are.
pub fn config_with_template_defaults(config: &BivvyConfig, registry: &Registry) -> BivvyConfig {
    let mut filled = config.clone();
    for step in filled.steps.values_mut() {
        let template = step.template.as_ref().and_then(|name| registry.get(name));
        if let Some(template) = template {
            let template_step = template.step_with_inputs(&step.inputs);
            *step = with_template_defaults(step, &template_step, None);
        }
    }
    filled
}

fn fill<T: Clone>(value: &mut Option<T>, default: &Option<T>) {
    if value.is_none() {
        value.clone_from(default);
    }
}

/// Return whether every condition that decides about `step` in `environment` is written in
/// its template.
pub fn uses_only_template_conditions(step: &StepConfig, environment: Option<&str>) -> bool {
    let environment_sets_precondition = environment
        .and_then(|name| step.scoping.environments.get(name))
        .is_some_and(|settings| settings.precondition.is_some());
    !sets_check(step, environment)
        && !environment_sets_precondition
        && step.satisfied_when.is_none()
        && step.execution.precondition.is_none()
}

fn sets_check(step: &StepConfig, environment: Option<&str>) -> bool {
    step.execution.check.is_some()
        || step.execution.checks.is_some()
        || environment
            .and_then(|name| step.scoping.environments.get(name))
            .is_some_and(|settings| settings.check.is_some())
}

fn merge_requires(template_requires: &[String], step_requires: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    template_requires
        .iter()
        .chain(step_requires)
        .filter(|name| seen.insert(name.as_str()))
        .cloned()
        .collect()
}

fn merge_env(
    template_env: &HashMap<String, String>,
    step_env: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = template_env.clone();
    merged.extend(step_env.clone());
    merged
}
