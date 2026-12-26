//! Workflow inclusion resolution, cycle detection, and precedence merging.
//!
//! Workflows can include other workflows via `{ workflow: <name> }` entries in
//! their `steps` list. This module expands nested workflows into a deduplicated
//! execution list while tracking each step's inclusion chain so that workflow
//! settings, environment variables, overrides, and force directives apply with
//! outer-overrides-inner precedence.

use std::collections::{HashMap, HashSet};

use crate::config::schema::{BivvyConfig, StepOverride, WorkflowConfig, WorkflowStepEntry};
use crate::error::{BivvyError, Result};

/// A single step resolved from a workflow (including nested included workflows)
/// along with its provenance and effective workflow-level modifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkflowStep {
    /// Step name.
    pub name: String,
    /// Chain of workflow names from outermost (index 0) to innermost (last)
    /// through which this step was first reached.
    pub workflow_chain: Vec<String>,
    /// Effective `StepOverride` merged along `workflow_chain`.
    pub step_override: Option<StepOverride>,
    /// Effective `non_interactive` setting resolved along `workflow_chain`.
    pub non_interactive: bool,
    /// Effective workflow default `after_always` setting resolved along `workflow_chain`.
    pub after_always_default: Option<bool>,
    /// Whether any workflow in `workflow_chain` forces this step.
    pub forced: bool,
}

/// Fully expanded workflow ready for dependency-graph construction and execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkflow {
    /// Outermost workflow name.
    pub name: String,
    /// Deduplicated steps in first-occurrence declaration order.
    pub steps: Vec<ResolvedWorkflowStep>,
}

impl ResolvedWorkflow {
    /// Flat list of unique step names in declaration order.
    pub fn step_names(&self) -> Vec<String> {
        self.steps.iter().map(|s| s.name.clone()).collect()
    }

    /// Map of step name to effective merged `StepOverride`.
    pub fn step_overrides_map(&self) -> HashMap<String, StepOverride> {
        self.steps
            .iter()
            .filter_map(|s| s.step_override.clone().map(|ov| (s.name.clone(), ov)))
            .collect()
    }

    /// Whether the named step runs non-interactively according to its workflow chain.
    pub fn step_non_interactive(&self, step_name: &str) -> bool {
        self.steps
            .iter()
            .find(|s| s.name == step_name)
            .is_some_and(|s| s.non_interactive)
    }

    /// Workflow-level default `after_always` setting for the named step, if set
    /// by any workflow in its inclusion chain (outermost explicit value wins).
    pub fn step_after_always_default(&self, step_name: &str) -> Option<bool> {
        self.steps
            .iter()
            .find(|s| s.name == step_name)
            .and_then(|s| s.after_always_default)
    }

    /// Workflow inclusion chain (outermost to innermost) for the named step.
    pub fn step_chain(&self, step_name: &str) -> Option<&[String]> {
        self.steps
            .iter()
            .find(|s| s.name == step_name)
            .map(|s| s.workflow_chain.as_slice())
    }

    /// Set of step names forced by any workflow in their inclusion chain.
    pub fn forced_steps(&self) -> HashSet<String> {
        self.steps
            .iter()
            .filter(|s| s.forced)
            .map(|s| s.name.clone())
            .collect()
    }
}

/// An item in a workflow's nested display tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowTreeItem {
    /// Direct step reference.
    Step(String),
    /// Nested included workflow.
    IncludedWorkflow(WorkflowTreeNode),
}

/// Cycle-safe tree representation of a workflow and its included workflows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowTreeNode {
    /// Workflow name.
    pub name: String,
    /// Workflow description, if defined.
    pub description: Option<String>,
    /// Ordered entries inside this workflow.
    pub items: Vec<WorkflowTreeItem>,
    /// True when the referenced workflow does not exist in configuration.
    pub unknown: bool,
    /// True when descending into this workflow would form a cycle.
    pub cycle: bool,
}

impl WorkflowTreeNode {
    /// Whether this workflow (or any descendant) includes another workflow.
    pub fn has_includes(&self) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item, WorkflowTreeItem::IncludedWorkflow(_)))
    }
}

/// Expand a workflow and all transitively included workflows into a
/// deduplicated [`ResolvedWorkflow`].
///
/// Steps are collected depth-first in declaration order. When the same step is
/// reachable through more than one path, it appears once at its first
/// occurrence and inherits workflow modifiers from that first inclusion chain.
///
/// Precedence along a step's inclusion chain `[outer, ..., inner]`:
/// - `settings.non_interactive`: outermost explicit `Some(bool)` wins; defaults
///   to `false` if unset throughout the chain.
/// - `overrides` and `auto_run_steps`: at each workflow level, per-step
///   `overrides.<step>` takes precedence over `auto_run_steps`; across levels,
///   outer workflows override inner workflows field-by-field.
/// - `force` / `force_all`: monotonic; a step is forced if any workflow in its
///   inclusion chain has `force_all: true` or lists the step in `force`.
///
/// # Errors
///
/// Returns `BivvyError::ConfigValidationError` if `workflow_name` is unknown,
/// any included workflow is unknown, or a cycle between workflows is detected.
pub fn resolve_workflow(config: &BivvyConfig, workflow_name: &str) -> Result<ResolvedWorkflow> {
    if !config.workflows.contains_key(workflow_name) {
        return Err(BivvyError::ConfigValidationError {
            message: format!("Unknown workflow: {}", workflow_name),
        });
    }

    let mut active_chain: Vec<String> = Vec::new();
    let mut completed_workflows: HashSet<String> = HashSet::new();
    let mut seen_steps: HashSet<String> = HashSet::new();
    let mut resolved_steps: Vec<ResolvedWorkflowStep> = Vec::new();

    expand_workflow(
        config,
        workflow_name,
        &mut active_chain,
        &mut completed_workflows,
        &mut seen_steps,
        &mut resolved_steps,
    )?;

    Ok(ResolvedWorkflow {
        name: workflow_name.to_string(),
        steps: resolved_steps,
    })
}

/// Build an ad-hoc [`ResolvedWorkflow`] for a direct `--step` run without
/// consulting `config.workflows`.
///
/// Steps are deduplicated in first-occurrence order and validated against
/// `config.steps`. No workflow overrides, force directives, or workflow
/// settings are applied.
///
/// # Errors
///
/// Returns `BivvyError::ConfigValidationError` if `step_names` is empty,
/// contains a blank name, or names any step not present in `config.steps`.
pub fn resolve_step_list(config: &BivvyConfig, step_names: &[String]) -> Result<ResolvedWorkflow> {
    if step_names.is_empty() || step_names.iter().any(|s| s.trim().is_empty()) {
        return Err(BivvyError::ConfigValidationError {
            message: "Empty step name passed to --step. Pass one or more configured step names, e.g. --step <name>.".to_string(),
        });
    }

    let mut seen: HashSet<&str> = HashSet::new();
    let mut unique: Vec<&str> = Vec::new();
    let mut missing: Vec<&str> = Vec::new();

    for name in step_names {
        if seen.insert(name.as_str()) {
            unique.push(name.as_str());
            if !config.steps.contains_key(name.as_str()) {
                missing.push(name.as_str());
            }
        }
    }

    if !missing.is_empty() {
        let mut available: Vec<&str> = config.steps.keys().map(String::as_str).collect();
        available.sort();
        let available_hint = if available.is_empty() {
            "No steps are configured.".to_string()
        } else {
            format!("Available steps: {}.", available.join(", "))
        };
        let label = if missing.len() == 1 {
            "Unknown step"
        } else {
            "Unknown steps"
        };
        return Err(BivvyError::ConfigValidationError {
            message: format!("{label}: {}. {available_hint}", missing.join(", ")),
        });
    }

    let steps = unique
        .into_iter()
        .map(|name| ResolvedWorkflowStep {
            name: name.to_string(),
            workflow_chain: Vec::new(),
            step_override: None,
            non_interactive: false,
            after_always_default: None,
            forced: false,
        })
        .collect();

    Ok(ResolvedWorkflow {
        name: String::new(),
        steps,
    })
}

fn expand_workflow(
    config: &BivvyConfig,
    workflow_name: &str,
    active_chain: &mut Vec<String>,
    completed_workflows: &mut HashSet<String>,
    seen_steps: &mut HashSet<String>,
    out: &mut Vec<ResolvedWorkflowStep>,
) -> Result<()> {
    if let Some(cycle_start) = active_chain.iter().position(|w| w == workflow_name) {
        let mut cycle: Vec<String> = active_chain[cycle_start..].to_vec();
        cycle.push(workflow_name.to_string());
        return Err(BivvyError::ConfigValidationError {
            message: format!(
                "Circular workflow inclusion detected: {}",
                cycle.join(" -> ")
            ),
        });
    }

    if completed_workflows.contains(workflow_name) {
        return Ok(());
    }

    let workflow =
        config
            .workflows
            .get(workflow_name)
            .ok_or_else(|| BivvyError::ConfigValidationError {
                message: if let Some(parent) = active_chain.last() {
                    format!(
                        "Workflow '{}' includes unknown workflow '{}'",
                        parent, workflow_name
                    )
                } else {
                    format!("Unknown workflow: {}", workflow_name)
                },
            })?;

    active_chain.push(workflow_name.to_string());

    for entry in &workflow.steps {
        match entry {
            WorkflowStepEntry::Step(step_name) => {
                if seen_steps.insert(step_name.clone()) {
                    out.push(resolve_step_for_chain(config, step_name, active_chain));
                }
            }
            WorkflowStepEntry::Workflow(include) => {
                expand_workflow(
                    config,
                    &include.workflow,
                    active_chain,
                    completed_workflows,
                    seen_steps,
                    out,
                )?;
            }
        }
    }

    active_chain.pop();
    completed_workflows.insert(workflow_name.to_string());
    Ok(())
}

fn resolve_step_for_chain(
    config: &BivvyConfig,
    step_name: &str,
    chain: &[String],
) -> ResolvedWorkflowStep {
    let mut merged_override = StepOverride::default();
    let mut non_interactive: Option<bool> = None;
    let mut after_always_default: Option<bool> = None;
    let mut forced = false;

    for wf_name in chain.iter().rev() {
        if let Some(wf) = config.workflows.get(wf_name) {
            let level_override = workflow_step_override(wf, step_name);
            merged_override = merge_step_override(merged_override, level_override);
            if wf.force_all || wf.force.iter().any(|f| f == step_name) {
                forced = true;
            }
        }
    }

    for wf_name in chain {
        if let Some(settings) = config
            .workflows
            .get(wf_name)
            .and_then(|wf| wf.settings.as_ref())
        {
            if non_interactive.is_none() {
                non_interactive = settings.non_interactive;
            }
            if after_always_default.is_none() {
                after_always_default = settings.after_always;
            }
            if non_interactive.is_some() && after_always_default.is_some() {
                break;
            }
        }
    }

    let step_override = if is_empty_override(&merged_override) {
        None
    } else {
        Some(merged_override)
    };

    ResolvedWorkflowStep {
        name: step_name.to_string(),
        workflow_chain: chain.to_vec(),
        step_override,
        non_interactive: non_interactive.unwrap_or(false),
        after_always_default,
        forced,
    }
}

fn workflow_step_override(wf: &WorkflowConfig, step_name: &str) -> StepOverride {
    let mut ov = wf.overrides.get(step_name).cloned().unwrap_or_default();
    if ov.auto_run.is_none() {
        ov.auto_run = wf.auto_run_steps;
    }
    ov
}

fn merge_step_override(base: StepOverride, overlay: StepOverride) -> StepOverride {
    StepOverride {
        skip_prompt: overlay.skip_prompt || base.skip_prompt,
        required: overlay.required.or(base.required),
        auto_run: overlay.auto_run.or(base.auto_run),
        prompt_on_rerun: overlay.prompt_on_rerun.or(base.prompt_on_rerun),
        rerun_window: overlay.rerun_window.or(base.rerun_window),
        run_lock: overlay.run_lock.or(base.run_lock),
        timeout: overlay.timeout.or(base.timeout),
        no_output_timeout: overlay.no_output_timeout.or(base.no_output_timeout),
        after_always: overlay.after_always.or(base.after_always),
        slot_weight: overlay.slot_weight.or(base.slot_weight),
        input_files: overlay.input_files.or(base.input_files),
        result_key: overlay.result_key.or(base.result_key),
        requires_passed: overlay.requires_passed.or(base.requires_passed),
        reuse_recorded_result: overlay.reuse_recorded_result.or(base.reuse_recorded_result),
    }
}

fn is_empty_override(ov: &StepOverride) -> bool {
    !ov.skip_prompt
        && ov.required.is_none()
        && ov.auto_run.is_none()
        && ov.prompt_on_rerun.is_none()
        && ov.rerun_window.is_none()
        && ov.run_lock.is_none()
        && ov.timeout.is_none()
        && ov.no_output_timeout.is_none()
        && ov.after_always.is_none()
        && ov.slot_weight.is_none()
        && ov.input_files.is_none()
        && ov.result_key.is_none()
        && ov.requires_passed.is_none()
        && ov.reuse_recorded_result.is_none()
}

/// Detect all unique workflow inclusion cycles in `config.workflows`.
///
/// Each returned cycle is a path of workflow names where the last element
/// repeats the first (e.g., `["a", "b", "a"]`). Diamond inclusions are not
/// cycles and are never reported.
pub fn find_workflow_cycles(config: &BivvyConfig) -> Vec<Vec<String>> {
    let mut workflow_names: Vec<&String> = config.workflows.keys().collect();
    workflow_names.sort();

    let mut cycles: Vec<Vec<String>> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    for start in workflow_names {
        let mut visited: HashSet<String> = HashSet::new();
        let mut path: Vec<String> = Vec::new();
        dfs_workflow_cycles(
            config,
            start,
            &mut visited,
            &mut path,
            &mut seen_keys,
            &mut cycles,
        );
    }

    cycles
}

fn dfs_workflow_cycles(
    config: &BivvyConfig,
    current: &str,
    visited: &mut HashSet<String>,
    path: &mut Vec<String>,
    seen_keys: &mut HashSet<String>,
    cycles: &mut Vec<Vec<String>>,
) {
    if let Some(cycle_start) = path.iter().position(|w| w == current) {
        let mut cycle: Vec<String> = path[cycle_start..].to_vec();
        let key = canonical_cycle_key(&cycle);
        if seen_keys.insert(key) {
            cycle.push(current.to_string());
            cycles.push(cycle);
        }
        return;
    }

    if visited.contains(current) {
        return;
    }

    visited.insert(current.to_string());
    path.push(current.to_string());

    if let Some(wf) = config.workflows.get(current) {
        for entry in &wf.steps {
            if let WorkflowStepEntry::Workflow(include) = entry {
                if config.workflows.contains_key(&include.workflow) {
                    dfs_workflow_cycles(
                        config,
                        &include.workflow,
                        visited,
                        path,
                        seen_keys,
                        cycles,
                    );
                }
            }
        }
    }

    path.pop();
}

/// Canonical rotation key so `a -> b -> a` and `b -> a -> b` deduplicate.
fn canonical_cycle_key(cycle_nodes: &[String]) -> String {
    if cycle_nodes.is_empty() {
        return String::new();
    }
    let min_pos = cycle_nodes
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.cmp(b))
        .map(|(i, _)| i)
        .unwrap_or(0);
    let rotated: Vec<&str> = cycle_nodes[min_pos..]
        .iter()
        .chain(cycle_nodes[..min_pos].iter())
        .map(String::as_str)
        .collect();
    rotated.join("->")
}

/// Collect every step name reachable from `workflow_name` (directly or through
/// transitively included workflows). Safe in the presence of cycles or unknown
/// workflow names.
pub fn collect_reachable_step_names(config: &BivvyConfig, workflow_name: &str) -> HashSet<String> {
    let mut steps = HashSet::new();
    let mut visited_workflows = HashSet::new();
    collect_steps_recursive(config, workflow_name, &mut visited_workflows, &mut steps);
    steps
}

fn collect_steps_recursive(
    config: &BivvyConfig,
    workflow_name: &str,
    visited_workflows: &mut HashSet<String>,
    steps: &mut HashSet<String>,
) {
    if !visited_workflows.insert(workflow_name.to_string()) {
        return;
    }
    if let Some(wf) = config.workflows.get(workflow_name) {
        for entry in &wf.steps {
            match entry {
                WorkflowStepEntry::Step(step_name) => {
                    steps.insert(step_name.clone());
                }
                WorkflowStepEntry::Workflow(include) => {
                    collect_steps_recursive(config, &include.workflow, visited_workflows, steps);
                }
            }
        }
    }
}

/// Maximum total nodes expanded in a display tree to guard against exponential
/// blowup on pathological chained diamond inclusions.
const MAX_DISPLAY_TREE_NODES: usize = 10_000;

/// Build a cycle-safe nested tree of steps and included workflows for display
/// in `bivvy list`, `bivvy status`, and JSON outputs.
pub fn build_workflow_tree(config: &BivvyConfig, workflow_name: &str) -> Option<WorkflowTreeNode> {
    if !config.workflows.contains_key(workflow_name) {
        return None;
    }
    let mut active_path = Vec::new();
    let mut remaining_nodes = MAX_DISPLAY_TREE_NODES;
    Some(build_tree_recursive(
        config,
        workflow_name,
        &mut active_path,
        &mut remaining_nodes,
    ))
}

fn build_tree_recursive(
    config: &BivvyConfig,
    workflow_name: &str,
    active_path: &mut Vec<String>,
    remaining_nodes: &mut usize,
) -> WorkflowTreeNode {
    if active_path.iter().any(|w| w == workflow_name) {
        return WorkflowTreeNode {
            name: workflow_name.to_string(),
            description: config
                .workflows
                .get(workflow_name)
                .and_then(|w| w.description.clone()),
            items: Vec::new(),
            unknown: false,
            cycle: true,
        };
    }

    let Some(workflow) = config.workflows.get(workflow_name) else {
        return WorkflowTreeNode {
            name: workflow_name.to_string(),
            description: None,
            items: Vec::new(),
            unknown: true,
            cycle: false,
        };
    };

    if *remaining_nodes == 0 {
        return WorkflowTreeNode {
            name: workflow_name.to_string(),
            description: workflow.description.clone(),
            items: Vec::new(),
            unknown: false,
            cycle: false,
        };
    }
    *remaining_nodes = remaining_nodes.saturating_sub(1);

    active_path.push(workflow_name.to_string());
    let mut items = Vec::with_capacity(workflow.steps.len());
    for entry in &workflow.steps {
        if *remaining_nodes == 0 {
            break;
        }
        match entry {
            WorkflowStepEntry::Step(step_name) => {
                *remaining_nodes = remaining_nodes.saturating_sub(1);
                items.push(WorkflowTreeItem::Step(step_name.clone()));
            }
            WorkflowStepEntry::Workflow(include) => {
                items.push(WorkflowTreeItem::IncludedWorkflow(build_tree_recursive(
                    config,
                    &include.workflow,
                    active_path,
                    remaining_nodes,
                )));
            }
        }
    }
    active_path.pop();

    WorkflowTreeNode {
        name: workflow_name.to_string(),
        description: workflow.description.clone(),
        items,
        unknown: false,
        cycle: false,
    }
}

/// Whether any workflow in `config.workflows` includes another workflow.
pub fn any_workflow_has_includes(config: &BivvyConfig) -> bool {
    config
        .workflows
        .values()
        .any(|wf| wf.steps.iter().any(WorkflowStepEntry::is_workflow))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(yaml: &str) -> BivvyConfig {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn resolves_single_included_workflow() {
        let config = parse(
            r#"
steps:
  fmt:
    command: cargo fmt --check
  test-core:
    command: cargo test -p core
  test-cli:
    command: cargo test -p cli
  lint:
    command: cargo clippy
workflows:
  rust-tests:
    steps: [test-core, test-cli]
  commit-gate:
    steps:
      - fmt
      - workflow: rust-tests
      - lint
"#,
        );

        let resolved = resolve_workflow(&config, "commit-gate").unwrap();
        assert_eq!(
            resolved.step_names(),
            vec!["fmt", "test-core", "test-cli", "lint"]
        );
        assert_eq!(
            resolved.step_chain("fmt"),
            Some(&["commit-gate".to_string()][..])
        );
        assert_eq!(
            resolved.step_chain("test-core"),
            Some(&["commit-gate".to_string(), "rust-tests".to_string()][..])
        );
    }

    #[test]
    fn resolves_deep_nesting() {
        let config = parse(
            r#"
steps:
  s1: { command: "true" }
  s2: { command: "true" }
  s3: { command: "true" }
  s4: { command: "true" }
workflows:
  level4:
    steps: [s4]
  level3:
    steps: [s3, { workflow: level4 }]
  level2:
    steps: [s2, { workflow: level3 }]
  level1:
    steps: [s1, { workflow: level2 }]
"#,
        );

        let resolved = resolve_workflow(&config, "level1").unwrap();
        assert_eq!(resolved.step_names(), vec!["s1", "s2", "s3", "s4"]);
        assert_eq!(
            resolved.step_chain("s4"),
            Some(
                &[
                    "level1".to_string(),
                    "level2".to_string(),
                    "level3".to_string(),
                    "level4".to_string(),
                ][..]
            )
        );
    }

    #[test]
    fn deduplicates_step_reached_through_diamond_workflows() {
        let config = parse(
            r#"
steps:
  shared: { command: "true" }
  left-step: { command: "true" }
  right-step: { command: "true" }
workflows:
  common:
    steps: [shared]
  left:
    steps:
      - workflow: common
      - left-step
  right:
    steps:
      - workflow: common
      - right-step
  outer:
    steps:
      - workflow: left
      - workflow: right
"#,
        );

        let resolved = resolve_workflow(&config, "outer").unwrap();
        assert_eq!(
            resolved.step_names(),
            vec!["shared", "left-step", "right-step"]
        );
        assert_eq!(
            resolved.step_chain("shared"),
            Some(
                &[
                    "outer".to_string(),
                    "left".to_string(),
                    "common".to_string()
                ][..]
            )
        );
        assert!(find_workflow_cycles(&config).is_empty());
    }

    #[test]
    fn rejects_direct_and_indirect_cycles() {
        let self_cycle = parse(
            r#"
workflows:
  a:
    steps:
      - workflow: a
"#,
        );
        let err = resolve_workflow(&self_cycle, "a").unwrap_err().to_string();
        assert!(err.contains("a -> a"), "got: {err}");
        assert_eq!(find_workflow_cycles(&self_cycle), vec![vec!["a", "a"]]);

        let three_cycle = parse(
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
        let err = resolve_workflow(&three_cycle, "a").unwrap_err().to_string();
        assert!(err.contains("a -> b -> c -> a"), "got: {err}");
        let cycles = find_workflow_cycles(&three_cycle);
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0], vec!["a", "b", "c", "a"]);
    }

    #[test]
    fn rejects_unknown_included_workflow() {
        let config = parse(
            r#"
workflows:
  outer:
    steps:
      - workflow: does-not-exist
"#,
        );
        let err = resolve_workflow(&config, "outer").unwrap_err().to_string();
        assert!(err.contains("does-not-exist"), "got: {err}");
        assert!(err.contains("outer"), "got: {err}");
    }

    #[test]
    fn settings_non_interactive_precedence_and_scoping() {
        let config = parse(
            r#"
steps:
  outer-step: { command: "true" }
  inner-step: { command: "true" }
workflows:
  inner:
    steps: [inner-step]
    settings:
      non_interactive: true
  outer-inherits:
    steps:
      - outer-step
      - workflow: inner
  outer-overrides-false:
    steps:
      - outer-step
      - workflow: inner
    settings:
      non_interactive: false
"#,
        );

        let inherited = resolve_workflow(&config, "outer-inherits").unwrap();
        assert!(!inherited.step_non_interactive("outer-step"));
        assert!(inherited.step_non_interactive("inner-step"));

        let overridden = resolve_workflow(&config, "outer-overrides-false").unwrap();
        assert!(!overridden.step_non_interactive("outer-step"));
        assert!(!overridden.step_non_interactive("inner-step"));
    }

    #[test]
    fn overrides_and_auto_run_steps_precedence() {
        let config = parse(
            r#"
steps:
  outer-step: { command: "true" }
  inner-a: { command: "true" }
  inner-b: { command: "true" }
workflows:
  inner:
    steps: [inner-a, inner-b]
    auto_run_steps: false
    overrides:
      inner-a:
        auto_run: true
        prompt_on_rerun: true
        rerun_window: "4h"
  outer:
    steps:
      - outer-step
      - workflow: inner
    overrides:
      inner-a:
        rerun_window: "0"
"#,
        );

        let resolved = resolve_workflow(&config, "outer").unwrap();
        let overrides = resolved.step_overrides_map();

        // outer-step is unaffected by inner's auto_run_steps
        assert!(!overrides.contains_key("outer-step"));

        // inner-b inherits inner's auto_run_steps: false
        assert_eq!(overrides["inner-b"].auto_run, Some(false));

        // inner-a merges outer's rerun_window over inner's while preserving inner's auto_run and prompt_on_rerun
        assert_eq!(overrides["inner-a"].auto_run, Some(true));
        assert_eq!(overrides["inner-a"].prompt_on_rerun, Some(true));
        assert_eq!(overrides["inner-a"].rerun_window.as_deref(), Some("0"));
    }

    #[test]
    fn force_is_scoped_and_monotonic() {
        let config = parse(
            r#"
steps:
  outer-step: { command: "true" }
  inner-step: { command: "true" }
workflows:
  inner:
    steps: [inner-step]
    force_all: true
  outer:
    steps:
      - outer-step
      - workflow: inner
"#,
        );

        let resolved = resolve_workflow(&config, "outer").unwrap();
        let forced = resolved.forced_steps();
        assert!(!forced.contains("outer-step"));
        assert!(forced.contains("inner-step"));
    }

    #[test]
    fn build_workflow_tree_handles_diamonds_cycles_and_unknowns() {
        let config = parse(
            r#"
workflows:
  leaf:
    steps: [s1]
  a:
    steps: [{ workflow: b }]
  b:
    steps: [{ workflow: a }]
  root:
    steps:
      - { workflow: leaf }
      - { workflow: leaf }
      - { workflow: missing }
"#,
        );

        let root = build_workflow_tree(&config, "root").unwrap();
        assert!(root.has_includes());
        assert_eq!(root.items.len(), 3);
        match &root.items[2] {
            WorkflowTreeItem::IncludedWorkflow(node) => {
                assert_eq!(node.name, "missing");
                assert!(node.unknown);
            }
            _ => panic!("expected unknown workflow node"),
        }

        let cyc = build_workflow_tree(&config, "a").unwrap();
        match &cyc.items[0] {
            WorkflowTreeItem::IncludedWorkflow(b) => match &b.items[0] {
                WorkflowTreeItem::IncludedWorkflow(a_back) => {
                    assert_eq!(a_back.name, "a");
                    assert!(a_back.cycle);
                }
                _ => panic!("expected cycle node"),
            },
            _ => panic!("expected b node"),
        }
    }

    #[test]
    fn chained_diamonds_resolve_in_linear_time() {
        let mut yaml = String::from("steps:\n  leaf:\n    command: \"true\"\nworkflows:\n");
        for i in 0..35 {
            yaml.push_str(&format!(
                "  w{i}:\n    steps:\n      - workflow: w{}\n      - workflow: w{}\n",
                i + 1,
                i + 1
            ));
        }
        yaml.push_str("  w35:\n    steps: [leaf]\n");

        let config = parse(&yaml);
        let resolved = resolve_workflow(&config, "w0").unwrap();
        assert_eq!(resolved.step_names(), vec!["leaf"]);
        assert!(find_workflow_cycles(&config).is_empty());
        assert_eq!(collect_reachable_step_names(&config, "w0").len(), 1);
        assert!(build_workflow_tree(&config, "w0").is_some());
    }

    #[test]
    fn step_override_run_lock_merges_and_is_not_empty() {
        let lock_true = StepOverride {
            run_lock: Some(true),
            ..Default::default()
        };
        let lock_false = StepOverride {
            run_lock: Some(false),
            ..Default::default()
        };
        let empty = StepOverride::default();

        assert!(!is_empty_override(&lock_true));
        assert!(!is_empty_override(&lock_false));
        assert!(is_empty_override(&empty));

        let merged_override = merge_step_override(lock_true.clone(), lock_false.clone());
        assert_eq!(merged_override.run_lock, Some(false));

        let merged_preserved = merge_step_override(lock_true, empty);
        assert_eq!(merged_preserved.run_lock, Some(true));
    }

    #[test]
    fn resolve_workflow_propagates_run_lock_overrides_across_includes() {
        let config = parse(
            r#"
steps:
  step-a: { command: "true" }
  step-b: { command: "true" }
workflows:
  inner:
    steps: [step-a, step-b]
    overrides:
      step-a:
        run_lock: true
      step-b:
        run_lock: true
  outer:
    steps:
      - workflow: inner
    overrides:
      step-b:
        run_lock: false
"#,
        );

        let resolved = resolve_workflow(&config, "outer").unwrap();
        let overrides = resolved.step_overrides_map();
        assert_eq!(overrides["step-a"].run_lock, Some(true));
        assert_eq!(overrides["step-b"].run_lock, Some(false));
    }

    #[test]
    fn resolve_workflow_propagates_timeout_overrides_across_includes() {
        use crate::config::TimeoutValue;

        let config = parse(
            r#"
steps:
  step-a: { command: "true" }
  step-b: { command: "true" }
workflows:
  inner:
    steps: [step-a, step-b]
    overrides:
      step-a:
        timeout: "5m"
        no_output_timeout: "1m"
      step-b:
        timeout: "10m"
        no_output_timeout: "2m"
  outer:
    steps:
      - workflow: inner
    overrides:
      step-b:
        timeout: "30m"
        no_output_timeout: "none"
"#,
        );

        let resolved = resolve_workflow(&config, "outer").unwrap();
        let overrides = resolved.step_overrides_map();
        assert_eq!(
            overrides["step-a"].timeout,
            Some(TimeoutValue::Duration("5m".to_string()))
        );
        assert_eq!(
            overrides["step-a"].no_output_timeout,
            Some(TimeoutValue::Duration("1m".to_string()))
        );
        assert_eq!(
            overrides["step-b"].timeout,
            Some(TimeoutValue::Duration("30m".to_string()))
        );
        assert_eq!(
            overrides["step-b"].no_output_timeout,
            Some(TimeoutValue::Duration("none".to_string()))
        );
    }

    #[test]
    fn step_override_after_always_merges_and_is_not_empty() {
        let always_true = StepOverride {
            after_always: Some(true),
            ..Default::default()
        };
        let always_false = StepOverride {
            after_always: Some(false),
            ..Default::default()
        };
        let empty = StepOverride::default();

        assert!(!is_empty_override(&always_true));
        assert!(!is_empty_override(&always_false));
        assert!(is_empty_override(&empty));

        let merged_override = merge_step_override(always_true.clone(), always_false);
        assert_eq!(merged_override.after_always, Some(false));

        let merged_preserved = merge_step_override(always_true, empty);
        assert_eq!(merged_preserved.after_always, Some(true));
    }

    #[test]
    fn resolve_workflow_propagates_after_always_defaults_and_overrides_across_includes() {
        let config = parse(
            r#"
steps:
  step-a: { command: "true" }
  step-b: { command: "true" }
  step-c: { command: "true" }
workflows:
  inner:
    steps: [step-a, step-b]
    settings:
      after_always: true
    overrides:
      step-b:
        after_always: true
  outer_inherits:
    steps:
      - workflow: inner
      - step-c
  outer_overrides:
    steps:
      - workflow: inner
    settings:
      after_always: false
    overrides:
      step-b:
        after_always: false
"#,
        );

        let inherited = resolve_workflow(&config, "outer_inherits").unwrap();
        assert_eq!(inherited.step_after_always_default("step-a"), Some(true));
        assert_eq!(inherited.step_after_always_default("step-b"), Some(true));
        assert_eq!(inherited.step_after_always_default("step-c"), None);
        assert_eq!(
            inherited.step_overrides_map()["step-b"].after_always,
            Some(true)
        );

        let overridden = resolve_workflow(&config, "outer_overrides").unwrap();
        assert_eq!(overridden.step_after_always_default("step-a"), Some(false));
        assert_eq!(
            overridden.step_overrides_map()["step-b"].after_always,
            Some(false)
        );
    }

    #[test]
    fn resolve_workflow_merges_slot_weight_overrides_across_includes() {
        use crate::config::{SlotWeight, SlotWeightKeyword};

        let config = parse(
            r#"
steps:
  step-a: { command: "true" }
  step-b: { command: "true" }
workflows:
  inner:
    steps: [step-a, step-b]
    overrides:
      step-a:
        slot_weight: 3
      step-b:
        slot_weight: all
  outer_inherits:
    steps:
      - workflow: inner
  outer_overrides:
    steps:
      - workflow: inner
    overrides:
      step-a:
        slot_weight: 0
"#,
        );

        let inherited = resolve_workflow(&config, "outer_inherits").unwrap();
        let inherited_map = inherited.step_overrides_map();
        assert_eq!(
            inherited_map["step-a"].slot_weight,
            Some(SlotWeight::Units(3))
        );
        assert_eq!(
            inherited_map["step-b"].slot_weight,
            Some(SlotWeight::Keyword(SlotWeightKeyword::All))
        );

        let overridden = resolve_workflow(&config, "outer_overrides").unwrap();
        let overridden_map = overridden.step_overrides_map();
        assert_eq!(
            overridden_map["step-a"].slot_weight,
            Some(SlotWeight::Units(0))
        );
        assert_eq!(
            overridden_map["step-b"].slot_weight,
            Some(SlotWeight::Keyword(SlotWeightKeyword::All))
        );
    }

    #[test]
    fn resolve_workflow_merges_requires_passed_and_reuse_recorded_result_across_includes() {
        let config = parse(
            r#"
steps:
  lint:
    command: "true"
  review:
    command: "true"
  test:
    command: "true"
workflows:
  inner:
    steps: [lint, review, test]
    overrides:
      test:
        requires_passed: [lint]
        reuse_recorded_result: false
  outer_inherits:
    steps:
      - workflow: inner
  outer_overrides:
    steps:
      - workflow: inner
    overrides:
      test:
        requires_passed:
          steps: [lint, review]
          hard: false
        reuse_recorded_result: true
"#,
        );

        let inherited = resolve_workflow(&config, "outer_inherits").unwrap();
        let inherited_map = inherited.step_overrides_map();
        assert_eq!(
            inherited_map["test"]
                .requires_passed
                .as_ref()
                .unwrap()
                .steps(),
            &["lint".to_string()]
        );
        assert_eq!(inherited_map["test"].reuse_recorded_result, Some(false));

        let overridden = resolve_workflow(&config, "outer_overrides").unwrap();
        let overridden_map = overridden.step_overrides_map();
        let rp = overridden_map["test"].requires_passed.as_ref().unwrap();
        assert_eq!(rp.steps(), &["lint".to_string(), "review".to_string()]);
        assert!(!rp.is_hard());
        assert_eq!(overridden_map["test"].reuse_recorded_result, Some(true));
    }

    #[test]
    fn resolve_workflow_merges_result_key_across_includes() {
        let config = parse(
            r#"
steps:
  review:
    command: "git status"
workflows:
  inner:
    steps: [review]
    overrides:
      review:
        result_key:
          env: [INNER_MESSAGE]
  outer_inherits:
    steps:
      - workflow: inner
  outer_overrides:
    steps:
      - workflow: inner
    overrides:
      review:
        result_key:
          env: [OUTER_MESSAGE]
"#,
        );

        for (workflow, expected) in [
            ("outer_inherits", "INNER_MESSAGE"),
            ("outer_overrides", "OUTER_MESSAGE"),
        ] {
            let overrides = resolve_workflow(&config, workflow)
                .unwrap()
                .step_overrides_map();
            let result_key = overrides["review"].result_key.as_ref().unwrap();
            assert_eq!(result_key.env, vec![expected]);
        }
    }

    #[test]
    fn resolve_step_list_single_and_multiple_deduplicates() {
        let config = parse(
            r#"
steps:
  install_deps:
    command: "rustc --version"
  migrate_db:
    command: "rustc --version"
  seed_db:
    command: "rustc --version"
workflows:
  default:
    steps: [install_deps, migrate_db]
    force_all: true
    force: [install_deps]
    settings:
      non_interactive: true
      after_always: true
    overrides:
      install_deps:
        auto_run: false
"#,
        );

        let single = resolve_step_list(&config, &["install_deps".to_string()]).unwrap();
        assert_eq!(single.step_names(), vec!["install_deps"]);
        assert!(single.name.is_empty());
        assert!(single.steps[0].workflow_chain.is_empty());
        assert!(!single.step_non_interactive("install_deps"));
        assert_eq!(single.step_after_always_default("install_deps"), None);
        assert!(single.step_overrides_map().is_empty());
        assert!(single.forced_steps().is_empty());

        let multi = resolve_step_list(
            &config,
            &[
                "migrate_db".to_string(),
                "install_deps".to_string(),
                "migrate_db".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(multi.step_names(), vec!["migrate_db", "install_deps"]);
    }

    #[test]
    fn resolve_step_list_unknown_single_step_names_step_and_available() {
        let config = parse(
            r#"
steps:
  alpha:
    command: "rustc --version"
  beta:
    command: "rustc --version"
"#,
        );

        let err = resolve_step_list(&config, &["ghost".to_string()]).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Unknown step: ghost. Available steps: alpha, beta."),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn resolve_step_list_unknown_multiple_steps_names_all_missing() {
        let config = parse(
            r#"
steps:
  alpha:
    command: "rustc --version"
"#,
        );

        let err = resolve_step_list(
            &config,
            &[
                "alpha".to_string(),
                "ghost_one".to_string(),
                "ghost_two".to_string(),
                "ghost_one".to_string(),
            ],
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Unknown steps: ghost_one, ghost_two. Available steps: alpha."),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn resolve_step_list_unknown_step_when_no_steps_configured() {
        let config = parse("app_name: Empty\n");

        let err = resolve_step_list(&config, &["ghost".to_string()]).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Unknown step: ghost. No steps are configured."),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn resolve_step_list_rejects_empty_or_blank_step_name() {
        let config = parse(
            r#"
steps:
  alpha:
    command: "rustc --version"
"#,
        );

        for invalid in [
            vec![],
            vec!["".to_string()],
            vec!["alpha".to_string(), "   ".to_string()],
            vec!["alpha".to_string(), "".to_string()],
        ] {
            let err = resolve_step_list(&config, &invalid).unwrap_err();
            assert!(
                matches!(err, BivvyError::ConfigValidationError { .. }),
                "expected ConfigValidationError for {invalid:?}, got {err:?}"
            );
            assert!(
                err.to_string().contains("--step"),
                "expected actionable --step message for {invalid:?}, got: {err}"
            );
        }
    }
}
