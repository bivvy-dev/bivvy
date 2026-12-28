//! Finds template inputs a step has to set and doesn't, or sets to an unusable value.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::checks::{Check, SatisfactionCondition};
use crate::config::interpolation::extract_variables;
use crate::config::schema::VarDefinition;
use crate::config::StepConfig;
use crate::registry::template::{InputType, Template, TemplateInput};
use crate::steps::ResolvedStep;

/// Describe every input of `template` that `step` has to set and leaves out.
pub fn missing_inputs(step_name: &str, step: &StepConfig, template: &Template) -> Vec<String> {
    describe_missing(step_name, step, template)
        .map(|(_, problem)| problem)
        .collect()
}

/// A templated step as a run sees it.
pub struct StepInRun<'s> {
    /// The step as it is written in the project.
    pub written: &'s StepConfig,
    /// The step with everything from its template and the active environment.
    pub resolved: &'s ResolvedStep,
    /// The step's effective `input_files`.
    pub input_files: &'s [String],
}

/// Describe every input of `template` without which the checks or the `input_files` of
/// `step` can't work: a required one that is missing, and a path that is not inside the
/// project. `vars` are the project's own variables, which can also give a value.
pub fn problems_in_run(
    step: &StepInRun<'_>,
    template: &Template,
    vars: &HashMap<String, VarDefinition>,
) -> Vec<String> {
    let step_name = &step.resolved.name;
    let used = used_variables(step);
    let has_var = |name: &str| {
        let is_path = template
            .inputs
            .get(name)
            .is_some_and(|input| input.input_type == InputType::Path);
        !is_path && vars.contains_key(name)
    };
    let missing = describe_missing(step_name, step.written, template)
        .filter(|(name, _)| used.contains(*name) && !has_var(name))
        .map(|(_, problem)| problem);
    let unusable = sorted_inputs(template)
        .filter(|(name, input)| input.input_type == InputType::Path && used.contains(*name))
        .filter_map(|(name, input)| {
            let value = step.written.inputs.get(name)?;
            let problem = input.validate(name, Some(value)).err()?;
            let problem = format!("Step '{step_name}': {problem}");
            Some(with_example(problem, name, input))
        });
    missing.chain(unusable).collect()
}

fn used_variables(step: &StepInRun<'_>) -> HashSet<String> {
    let execution = &step.resolved.execution;
    let checks = execution
        .effective_check()
        .into_iter()
        .chain(execution.effective_precondition())
        .map(SatisfactionCondition::Check)
        .chain(step.resolved.satisfied_when.iter().cloned());
    checks
        .flat_map(|condition| variables_in_condition(&condition))
        .chain(
            step.input_files
                .iter()
                .flat_map(|text| extract_variables(text)),
        )
        .collect()
}

fn variables_in_condition(condition: &SatisfactionCondition) -> HashSet<String> {
    match condition {
        SatisfactionCondition::Check(check) => variables_in_check(check),
        SatisfactionCondition::Ref { .. } => HashSet::new(),
    }
}

fn variables_in_check(check: &Check) -> HashSet<String> {
    match check {
        Check::Presence {
            target, command, ..
        } => [target, command]
            .into_iter()
            .flatten()
            .flat_map(|text| extract_variables(text))
            .collect(),
        Check::Execution { command, .. } => extract_variables(command),
        Check::Change { target, .. } => extract_variables(target),
        Check::All { checks, .. } | Check::Any { checks, .. } => {
            checks.iter().flat_map(variables_in_check).collect()
        }
    }
}

fn describe_missing<'t>(
    step_name: &'t str,
    step: &'t StepConfig,
    template: &'t Template,
) -> impl Iterator<Item = (&'t String, String)> {
    let template_name = step.template.as_deref().unwrap_or(&template.name);
    sorted_inputs(template)
        .filter(move |(name, input)| input.must_be_set() && !is_provided(step, name, input))
        .map(move |(name, input)| {
            let prompt_note = if is_prompted(step, name) {
                ", and a prompt can't set it"
            } else {
                ""
            };
            let problem = format!(
                "Step '{step_name}' is missing required input '{name}' for template '{template_name}'{prompt_note}"
            );
            (name, with_example(problem, name, input))
        })
}

fn sorted_inputs(template: &Template) -> impl Iterator<Item = (&String, &TemplateInput)> {
    let inputs: BTreeMap<_, _> = template.inputs.iter().collect();
    inputs.into_iter()
}

fn is_provided(step: &StepConfig, name: &str, input: &TemplateInput) -> bool {
    let can_be_prompted = input.input_type != InputType::Path;
    step.inputs.contains_key(name) || (can_be_prompted && is_prompted(step, name))
}

fn is_prompted(step: &StepConfig, name: &str) -> bool {
    let prompts = &step.output_settings.prompts;
    prompts.iter().any(|prompt| prompt.key == name)
}

fn with_example(problem: String, name: &str, input: &TemplateInput) -> String {
    match input.how_to_set(name) {
        Some(line) => format!("{problem}. Add this line to the step, with your own value: {line}"),
        None => problem,
    }
}
