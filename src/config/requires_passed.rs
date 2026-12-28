//! Checks the `requires_passed` lists of steps, environment overrides and workflow overrides.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_yaml::Value;

use super::schema::{BivvyConfig, StepConfig, StepOverride};
use super::state::StateValidationIssue;
use super::workflow_resolver::resolve_workflow;

/// Return the step names in `names` once each, in the order they are listed.
pub fn unique_step_names(names: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    names
        .iter()
        .filter(|name| seen.insert(name.as_str()))
        .cloned()
        .collect()
}

/// What a YAML file configures.
#[derive(Debug, Clone, Copy)]
pub(crate) enum YamlFile<'a> {
    /// A configuration with `steps` and `workflows`.
    Config,
    /// The workflow with this name, on its own or together with steps.
    Workflow(&'a str),
    /// The step with this name.
    Step(&'a str),
    /// A template with a `name` and a `step`.
    Template,
}

/// Describe the first `requires_passed` in `file` that is not a list, and how to write it.
pub(crate) fn describe_unlisted_requirement(value: &Value, file: YamlFile<'_>) -> Option<String> {
    match file {
        YamlFile::Step(name) => in_step(name, value),
        YamlFile::Template => {
            let name = value
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            unlisted_requirement(&format!("Template '{name}'"), value.get("step")?)
        }
        YamlFile::Config => in_steps(value).or_else(|| {
            named_entries(value.get("workflows"))
                .find_map(|(name, workflow)| in_workflow(name, workflow))
        }),
        YamlFile::Workflow(name) => {
            in_steps(value).or_else(|| in_workflow(name, value.get("workflow").unwrap_or(value)))
        }
    }
}

/// Describe why `content` could not be read as `file`.
pub(crate) fn describe_parse_error(
    content: &str,
    error: &serde_yaml::Error,
    file: YamlFile<'_>,
) -> String {
    serde_yaml::from_str(content)
        .ok()
        .and_then(|value| describe_unlisted_requirement(&value, file))
        .unwrap_or_else(|| error.to_string())
}

fn named_entries(mapping: Option<&Value>) -> impl Iterator<Item = (&str, &Value)> {
    mapping
        .and_then(Value::as_mapping)
        .into_iter()
        .flatten()
        .filter_map(|(name, entry)| Some((name.as_str()?, entry)))
}

fn in_steps(value: &Value) -> Option<String> {
    named_entries(value.get("steps")).find_map(|(name, step)| in_step(name, step))
}

fn in_step(name: &str, step: &Value) -> Option<String> {
    let place = format!("Step '{name}'");
    unlisted_requirement(&place, step).or_else(|| {
        named_entries(step.get("environments")).find_map(|(environment, entry)| {
            unlisted_requirement(&format!("{place} environment '{environment}'"), entry)
        })
    })
}

fn in_workflow(name: &str, workflow: &Value) -> Option<String> {
    named_entries(workflow.get("overrides")).find_map(|(step, entry)| {
        unlisted_requirement(
            &format!("Workflow '{name}' override for step '{step}'"),
            entry,
        )
    })
}

fn unlisted_requirement(place: &str, entry: &Value) -> Option<String> {
    let configured = entry
        .get("requires_passed")
        .filter(|configured| !configured.is_sequence() && !configured.is_null())?;
    let names: Vec<&str> = match configured {
        Value::String(name) => vec![name],
        _ => configured
            .get("steps")
            .and_then(Value::as_sequence)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect(),
    };
    let list = if names.is_empty() {
        "step-name".to_string()
    } else {
        names.join(", ")
    };
    Some(format!(
        "{place}: requires_passed takes a list of step names. Write it as requires_passed: [{list}]"
    ))
}

/// Find `requires_passed` lists that name no step, an undefined step or the step itself,
/// and steps that need each other in some environment or workflow.
pub fn collect_requires_passed_validation_errors(
    config: &BivvyConfig,
) -> Vec<StateValidationIssue> {
    let mut issues = Vec::new();
    for (step_name, step) in sorted(&config.steps) {
        let place = format!("Step '{step_name}'");
        let base = step.requires_passed.as_deref().unwrap_or_default();
        issues.extend(list_issues(config, step_name, base, &place, None));
        for (environment, step_override) in sorted(&step.scoping.environments) {
            let names = step_override.requires_passed.as_deref().unwrap_or_default();
            let place = format!("{place} environment '{environment}'");
            issues.extend(list_issues(config, step_name, names, &place, None));
        }
    }
    for (workflow_name, workflow) in sorted(&config.workflows) {
        for (step_name, step_override) in sorted(&workflow.overrides) {
            let names = step_override.requires_passed.as_deref().unwrap_or_default();
            let place = format!("Workflow '{workflow_name}' override for step '{step_name}'");
            let workflow = Some(workflow_name.as_str());
            issues.extend(list_issues(config, step_name, names, &place, workflow));
        }
    }
    issues.extend(cycle_issues(config));
    issues
}

fn sorted<T>(entries: &HashMap<String, T>) -> BTreeMap<&String, &T> {
    entries.iter().collect()
}

fn list_issues(
    config: &BivvyConfig,
    owner: &str,
    names: &[String],
    place: &str,
    workflow: Option<&str>,
) -> Vec<StateValidationIssue> {
    names
        .iter()
        .enumerate()
        .filter_map(|(position, name)| {
            if name.trim().is_empty() {
                Some(format!(
                    "{place} requires_passed[{position}] must not be empty"
                ))
            } else if name == owner {
                Some(format!(
                    "{place} requires_passed cannot reference itself ('{owner}')"
                ))
            } else if !config.steps.contains_key(name) {
                Some(format!(
                    "{place} requires_passed references undefined step '{name}'"
                ))
            } else {
                None
            }
        })
        .map(|message| StateValidationIssue {
            message,
            step: Some(owner.to_string()),
            workflow: workflow.map(str::to_string),
        })
        .collect()
}

struct Need {
    step: String,
    is_requirement: bool,
}

type Needs = BTreeMap<String, Vec<Need>>;

fn cycle_issues(config: &BivvyConfig) -> Vec<StateValidationIssue> {
    let mut reported = HashSet::new();
    let mut issues = Vec::new();
    for (environment, workflow) in places_that_change_needs(config) {
        let needs = needs_in(config, environment, workflow);
        for start in needs.keys() {
            let Some(cycle) = find_cycle(&needs, start) else {
                continue;
            };
            let members: BTreeSet<String> = cycle.iter().cloned().collect();
            if !reported.insert(members) {
                continue;
            }
            issues.push(StateValidationIssue {
                message: format!(
                    "Circular requires_passed dependency detected{}: {}",
                    describe_place(environment, workflow),
                    cycle.join(" -> ")
                ),
                step: Some(start.clone()),
                workflow: workflow.map(str::to_string),
            });
        }
    }
    issues
}

fn places_that_change_needs(config: &BivvyConfig) -> Vec<(Option<&str>, Option<&str>)> {
    let environments: BTreeSet<&str> = config
        .steps
        .values()
        .flat_map(|step| &step.scoping.environments)
        .filter(|(_, entry)| entry.requires_passed.is_some() || entry.depends_on.is_some())
        .map(|(name, _)| name.as_str())
        .collect();
    let workflows: BTreeSet<&str> = config
        .workflows
        .keys()
        .filter(|name| {
            overrides_of(config, name)
                .values()
                .any(|step_override| step_override.requires_passed.is_some())
        })
        .map(String::as_str)
        .collect();
    let every_environment = || std::iter::once(None).chain(environments.iter().copied().map(Some));
    std::iter::once(None)
        .chain(workflows.iter().copied().map(Some))
        .flat_map(|workflow| every_environment().map(move |environment| (environment, workflow)))
        .collect()
}

fn describe_place(environment: Option<&str>, workflow: Option<&str>) -> String {
    match (environment, workflow) {
        (None, None) => String::new(),
        (Some(environment), None) => format!(" in environment '{environment}'"),
        (None, Some(workflow)) => format!(" in workflow '{workflow}'"),
        (Some(environment), Some(workflow)) => {
            format!(" in workflow '{workflow}' and environment '{environment}'")
        }
    }
}

fn overrides_of(config: &BivvyConfig, workflow: &str) -> HashMap<String, StepOverride> {
    match resolve_workflow(config, workflow) {
        Ok(resolved) => resolved.step_overrides_map(),
        Err(_) => config
            .workflows
            .get(workflow)
            .map(|workflow| workflow.overrides.clone())
            .unwrap_or_default(),
    }
}

fn needs_in(config: &BivvyConfig, environment: Option<&str>, workflow: Option<&str>) -> Needs {
    let overrides = workflow
        .map(|workflow| overrides_of(config, workflow))
        .unwrap_or_default();
    config
        .steps
        .iter()
        .map(|(name, step)| {
            let needs = needs_of(step, environment, overrides.get(name))
                .into_iter()
                .filter(|need| need.step != *name && config.steps.contains_key(&need.step))
                .collect();
            (name.clone(), needs)
        })
        .collect()
}

fn needs_of(
    step: &StepConfig,
    environment: Option<&str>,
    workflow_override: Option<&StepOverride>,
) -> Vec<Need> {
    let environment = environment.and_then(|name| step.scoping.environments.get(name));
    let required = workflow_override
        .and_then(|entry| entry.requires_passed.as_ref())
        .or_else(|| environment.and_then(|entry| entry.requires_passed.as_ref()))
        .or(step.requires_passed.as_ref())
        .into_iter()
        .flatten()
        .map(|name| (name, true));
    let depends_on = environment
        .and_then(|entry| entry.depends_on.as_ref())
        .unwrap_or(&step.depends_on)
        .iter()
        .map(|name| (name, false));
    required
        .chain(depends_on)
        .map(|(step, is_requirement)| Need {
            step: step.clone(),
            is_requirement,
        })
        .collect()
}

fn find_cycle(needs: &Needs, start: &str) -> Option<Vec<String>> {
    let mut search = CycleSearch {
        needs,
        visited: HashSet::new(),
        path: Vec::new(),
    };
    search.visit(start, false)
}

struct CycleSearch<'n> {
    needs: &'n Needs,
    visited: HashSet<String>,
    path: Vec<(String, bool)>,
}

impl CycleSearch<'_> {
    fn visit(&mut self, step: &str, is_required: bool) -> Option<Vec<String>> {
        if let Some(position) = self.path.iter().position(|(name, _)| name == step) {
            let members = &self.path[position..];
            let has_requirement = is_required || members[1..].iter().any(|(_, required)| *required);
            return has_requirement.then(|| {
                let names = members.iter().map(|(name, _)| name.clone());
                names.chain(std::iter::once(step.to_string())).collect()
            });
        }
        if !self.visited.insert(step.to_string()) {
            return None;
        }
        self.path.push((step.to_string(), is_required));
        let needs = self.needs;
        let cycle = needs
            .get(step)
            .into_iter()
            .flatten()
            .find_map(|need| self.visit(&need.step, need.is_requirement));
        self.path.pop();
        cycle
    }
}

#[cfg(test)]
mod tests;
