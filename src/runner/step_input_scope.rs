//! Compares a step's own inputs with its last run, for change checks on the project folder.

use crate::checks::input_scope::{InputScope, ScopeComparison};
use crate::config::interpolation::InterpolationContext;
use crate::state::LastRunOutcome;
use crate::steps::ResolvedStep;

use super::result_reuse::ResultSession;
use super::satisfaction::LatestResult;
use super::tool_lookup::ToolLookup;

/// The inputs of one step, identified by the same fingerprint as its recorded results.
pub struct StepInputScope<'a> {
    /// The results used by this run.
    pub session: &'a ResultSession<'a>,
    /// The step.
    pub step: &'a ResolvedStep,
    /// Values for the step's variables.
    pub interpolation: &'a InterpolationContext,
    /// Whether the user can be asked.
    pub interactive: bool,
    /// Looks for the tools the step requires.
    pub tools: &'a dyn ToolLookup,
}

impl InputScope for StepInputScope<'_> {
    fn compare_with_last_run(&self) -> ScopeComparison {
        let history =
            self.session
                .look_up(self.step, self.interpolation, self.interactive, self.tools);
        let Some(current) = history.current else {
            return ScopeComparison::Unknown {
                reason: match history.latest {
                    LatestResult::None { reason } => reason,
                    LatestResult::Passed(_) | LatestResult::Failed(_) => {
                        "its inputs could not be read".to_string()
                    }
                },
            };
        };
        let passing_run = history
            .last_run_here
            .filter(|run| run.outcome == LastRunOutcome::Pass);
        match passing_run.and_then(|run| run.fingerprint) {
            Some(fingerprint) if fingerprint == current => ScopeComparison::Unchanged,
            Some(_) => ScopeComparison::Changed,
            None => ScopeComparison::NoPassingRun,
        }
    }
}
