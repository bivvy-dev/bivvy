//! Finds the steps whose settings matter for a run.

use std::collections::HashSet;

use crate::checks::SatisfactionCondition;
use crate::error::Result;
use crate::steps::ResolvedStep;

use super::decision::effective_requires_passed;
use super::plan::build_execution_plan;
use super::result_reuse::owner_of_check;
use super::workflow::{RunOptions, WorkflowRunner};

/// A step that a run looks at.
pub struct NeededStep<'s> {
    /// The step.
    pub step: &'s ResolvedStep,
    /// The step's effective `input_files` in this run.
    pub input_files: Vec<String>,
}

impl WorkflowRunner<'_> {
    /// Return the steps that a run with `options` looks at: those that it visits, those
    /// that they need to have passed, and those whose checks they refer to.
    ///
    /// # Errors
    ///
    /// Returns an error if the run itself can't be planned.
    pub fn steps_needed_by(&self, options: &RunOptions) -> Result<Vec<NeededStep<'_>>> {
        let (workflow_name, workflow) = self.resolve_target(options)?;
        let graph = self.build_graph_from_resolved_with_mode(&workflow, workflow_name.is_none())?;
        let plan = build_execution_plan(&graph, &workflow.step_names(), options, &self.steps)?;
        let overrides = workflow.step_overrides_map();

        let mut seen = HashSet::new();
        let mut needed = Vec::new();
        let mut waiting = plan.steps_to_run;
        while let Some(name) = waiting.pop() {
            let Some(step) = self.steps.get(&name).filter(|_| seen.insert(name.clone())) else {
                continue;
            };
            waiting.extend(effective_requires_passed(step, &name, &overrides));
            waiting.extend(self.owners_of_checks(step));
            let input_files = overrides
                .get(&name)
                .and_then(|step_override| step_override.input_files.clone())
                .unwrap_or_else(|| step.execution.input_files.clone());
            needed.push(NeededStep { step, input_files });
        }
        needed.sort_by(|a, b| a.step.name.cmp(&b.step.name));
        Ok(needed)
    }

    fn owners_of_checks(&self, step: &ResolvedStep) -> Vec<String> {
        step.satisfied_when
            .iter()
            .filter_map(|condition| match condition {
                SatisfactionCondition::Ref { check_ref } => owner_of_check(&self.steps, check_ref),
                SatisfactionCondition::Check(_) => None,
            })
            .map(|owner| owner.name.clone())
            .collect()
    }
}
