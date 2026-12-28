//! Looks for the tools that steps require, only when a step's results are compared.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::requirements::checker::GapChecker;
use crate::requirements::status::RequirementStatus;
use crate::state::ToolPresence;
use crate::steps::ResolvedStep;

use super::result_reuse::ResultSession;

/// Tells which of the tools in a step's `requires` are installed.
pub trait ToolLookup {
    /// Return one entry for each tool in the `requires` of `step`.
    fn tools_of(&self, step: &ResolvedStep) -> BTreeMap<String, ToolPresence>;
}

/// The tools that were found for each step, by step name.
pub type StepTools = HashMap<String, BTreeMap<String, ToolPresence>>;

impl ToolLookup for StepTools {
    fn tools_of(&self, step: &ResolvedStep) -> BTreeMap<String, ToolPresence> {
        self.get(&step.name).cloned().unwrap_or_default()
    }
}

/// Looks for tools at the moment they are asked for, so a step whose results are not
/// compared runs no requirement check.
pub struct ToolsOnDemand<'l, 'c> {
    session: &'l ResultSession<'l>,
    checker: RefCell<Option<&'l mut GapChecker<'c>>>,
}

impl<'l, 'c> ToolsOnDemand<'l, 'c> {
    /// Prepare to look for tools with `checker`. A tool that was not usable is looked
    /// for again if a step has ended since the last time.
    pub fn new(
        session: &'l ResultSession<'l>,
        mut checker: Option<&'l mut GapChecker<'c>>,
    ) -> Self {
        if let Some(checker) = checker.as_deref_mut() {
            session.forget_tools_changed_by_steps(checker);
        }
        Self {
            session,
            checker: RefCell::new(checker),
        }
    }
}

impl ToolLookup for ToolsOnDemand<'_, '_> {
    fn tools_of(&self, step: &ResolvedStep) -> BTreeMap<String, ToolPresence> {
        let mut checker = self.checker.borrow_mut();
        let provided = self.session.provided_requirements();
        let tools = tools_present(&step.requires, checker.as_deref_mut(), provided);
        if let Some(checker) = checker.as_deref() {
            self.session.note_requirement_commands(checker);
        }
        tools
    }
}

/// Return whether each tool in `requires` is installed. `provided` names count as
/// installed, and so does every tool when there is no `checker`.
fn tools_present(
    requires: &[String],
    mut checker: Option<&mut GapChecker<'_>>,
    provided: &HashSet<String>,
) -> BTreeMap<String, ToolPresence> {
    requires
        .iter()
        .map(|name| {
            let is_missing = !provided.contains(name)
                && checker
                    .as_deref_mut()
                    .is_some_and(|checker| is_missing(&checker.check_one(name)));
            let presence = if is_missing {
                ToolPresence::Missing
            } else {
                ToolPresence::Installed
            };
            (name.clone(), presence)
        })
        .collect()
}

fn is_missing(status: &RequirementStatus) -> bool {
    matches!(
        status,
        RequirementStatus::Missing { .. }
            | RequirementStatus::ServiceDown {
                binary_present: false,
                ..
            }
    )
}

#[cfg(test)]
mod tests;
