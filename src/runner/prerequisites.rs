//! Looks for the tools and services a step needs, only when it needs them.

use std::collections::HashSet;

use crate::checks::presence::infer_kind;
use crate::checks::{ChangeKind, Check, PresenceKind};
use crate::error::{BivvyError, Result};
use crate::requirements::checker::GapChecker;
use crate::requirements::installer::{
    self, handle_gaps_silently, GapsOutcome, InstallerContext, SilentOutcome,
};
use crate::requirements::prerequisite::UnmetRequirement;
use crate::requirements::status::GapResult;
use crate::steps::ResolvedStep;
use crate::ui::UserInterface;

use super::decision::BlockReason;
use super::result_reuse::ResultSession;
use super::workflow::RunOptions;

/// Return what a step needs that is not in place.
pub(super) fn gaps_of(
    step: &ResolvedStep,
    checker: Option<&mut GapChecker<'_>>,
    provided: &HashSet<String>,
) -> Vec<GapResult> {
    let provided = (!provided.is_empty()).then_some(provided);
    checker
        .map(|checker| checker.check_step(step, provided))
        .unwrap_or_default()
}

/// Return whether a missing tool can be why the step's precondition fails.
///
/// That is only possible when the precondition runs a command or looks for a tool.
pub(super) fn precondition_needs_tools(step: &ResolvedStep, gaps: &[GapResult]) -> bool {
    step.execution
        .effective_precondition()
        .is_some_and(|precondition| uses_tools(&precondition))
        && gaps.iter().any(|gap| !gap.status.can_proceed())
}

fn uses_tools(check: &Check) -> bool {
    match check {
        Check::Execution { .. } => true,
        Check::Presence {
            target,
            kind,
            command,
            ..
        } => infer_kind(target.as_deref(), *kind, command.as_deref()) != PresenceKind::File,
        Check::Change { kind, .. } => *kind == ChangeKind::Command,
        Check::All { checks, .. } | Check::Any { checks, .. } => checks.iter().any(uses_tools),
    }
}

/// What came of looking for a step's tools when nobody can be asked.
pub(super) enum ToolsWithoutAsking {
    /// Nothing was changed, and no missing tool keeps the step from going on.
    Unchanged,
    /// Tools were activated, so the step has to be decided about again.
    Activated,
    /// The step can't run.
    Blocked(BlockReason),
}

/// Provides tools in a run that has nobody to ask.
pub(super) struct SilentProvider<'r, 's> {
    pub session: &'r ResultSession<'s>,
    pub options: &'r RunOptions,
    pub installer: &'r InstallerContext,
}

impl SilentProvider<'_, '_> {
    /// Provide what a step needs to run its command.
    pub fn provide_for_run(
        &self,
        step: &ResolvedStep,
        checker: Option<&mut GapChecker<'_>>,
    ) -> ToolsWithoutAsking {
        self.provide(step, checker, |_| true)
    }

    /// Provide what the step's failing precondition may be missing.
    pub fn provide_for_precondition(
        &self,
        step: &ResolvedStep,
        checker: Option<&mut GapChecker<'_>>,
    ) -> ToolsWithoutAsking {
        self.provide(step, checker, |gaps| precondition_needs_tools(step, gaps))
    }

    fn provide(
        &self,
        step: &ResolvedStep,
        checker: Option<&mut GapChecker<'_>>,
        needs: impl Fn(&[GapResult]) -> bool,
    ) -> ToolsWithoutAsking {
        let Some(checker) = checker.filter(|_| !self.options.dry_run) else {
            return ToolsWithoutAsking::Unchanged;
        };
        let provided = &self.options.provided_requirements;
        let gaps = gaps_of(step, Some(&mut *checker), provided);
        if gaps.is_empty() || !needs(&gaps) {
            return ToolsWithoutAsking::Unchanged;
        }
        let SilentOutcome { outcome, warnings } =
            handle_gaps_silently(&gaps, checker, self.installer);
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        self.session
            .use_activated_folders(checker.activated_folders());
        match outcome {
            GapsOutcome::Ready { changed: true } => {
                self.session.files_may_have_changed();
                ToolsWithoutAsking::Activated
            }
            GapsOutcome::Ready { changed: false } => ToolsWithoutAsking::Unchanged,
            GapsOutcome::Unmet(unmet) => block_reason(unmet)
                .map_or(ToolsWithoutAsking::Unchanged, ToolsWithoutAsking::Blocked),
        }
    }
}

/// Return the reason to block a step that needs `unmet`, or `None` when that is empty.
pub(super) fn block_reason(unmet: Vec<UnmetRequirement>) -> Option<BlockReason> {
    let mut unmet = unmet.into_iter();
    let first = unmet.next()?;
    Some(BlockReason::RequirementNotMet {
        requirement: first.requirement,
        failure: first.failure,
        hint: first.hint,
        also_unmet: unmet.collect(),
    })
}

/// Provide what is missing, asking the user where needed.
///
/// When a question can't be asked, the rest is handled as if nobody can be asked.
///
/// # Errors
///
/// Returns an error if an environment variable gives an answer that is not yes or no.
pub(super) fn provide(
    gaps: &[GapResult],
    checker: &mut GapChecker<'_>,
    ui: &mut dyn UserInterface,
    interactive: bool,
    installer: &InstallerContext,
) -> Result<GapsOutcome> {
    match installer::handle_gaps(gaps, checker, ui, interactive, installer) {
        Err(BivvyError::ShellError { message }) => {
            tracing::warn!("{message}");
            let gaps: Vec<GapResult> = gaps
                .iter()
                .map(|gap| GapResult {
                    requirement: gap.requirement.clone(),
                    status: checker.check_one(&gap.requirement),
                })
                .collect();
            let SilentOutcome { outcome, warnings } =
                handle_gaps_silently(&gaps, checker, installer);
            for warning in &warnings {
                ui.warning(warning);
            }
            Ok(match outcome {
                GapsOutcome::Ready { .. } => GapsOutcome::Ready { changed: true },
                unmet => unmet,
            })
        }
        outcome => outcome,
    }
}

#[cfg(test)]
mod tests;
