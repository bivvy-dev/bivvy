//! Applies the rerun window and `prompt_on_rerun` to a step that recorded results decide.
//!
//! These settings say whether to run, ask or leave a step alone. They never make a
//! step satisfied.

use chrono::{DateTime, Utc};

use super::satisfaction::{set_window_requests_rerun, ComputedSatisfaction, SatisfactionBasis};
use super::RerunWindow;
use crate::state::satisfaction::SatisfactionEvidence;

/// The settings that decide about running a step again.
#[derive(Debug, Clone, Default)]
pub struct RerunPolicy {
    /// The rerun window the user set, or `None` for the default one.
    pub set_window: Option<RerunWindow>,
    /// Whether `prompt_on_rerun` is on for the step.
    pub prompt_on_rerun: bool,
    /// Whether the user can be asked.
    pub interactive: bool,
    /// Whether results are shared between worktrees.
    pub tree_mode: bool,
}

/// What to do with a step once its conditions and recorded results are known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerunAction {
    /// The step is not satisfied, or its set window asks for a run.
    Run {
        /// Why the step runs.
        reason: String,
    },
    /// The step is satisfied.
    Satisfied,
    /// The step is satisfied by a recent pass, and the user wants to be asked.
    Ask,
    /// The step is not satisfied, and is left alone because nobody can be asked.
    PolicySkip,
}

/// Decide what to do with a step.
///
/// `last_success` is when the step last succeeded in this folder. Pass `None` when
/// recorded results may not be used, or the last run here did not finish.
pub fn apply_rerun_policy(
    computed: &ComputedSatisfaction,
    last_success: Option<DateTime<Utc>>,
    policy: &RerunPolicy,
) -> RerunAction {
    if set_window_requests_rerun(computed, policy.set_window.as_ref()) {
        return RerunAction::Run {
            reason: "the step's rerun window has passed".to_string(),
        };
    }
    let asks_before_rerun = policy.prompt_on_rerun
        && !policy.tree_mode
        && computed.basis == SatisfactionBasis::RecordedResult;
    let window = policy.set_window.clone().unwrap_or_default();
    let is_recent = |time: DateTime<Utc>| window.is_within_window(time);

    if computed.satisfied {
        let passed_at = match computed.evidence {
            SatisfactionEvidence::HistoricalRun { ran_at, .. } => Some(ran_at),
            _ => None,
        };
        let asks = asks_before_rerun && policy.interactive && passed_at.is_some_and(is_recent);
        return if asks {
            RerunAction::Ask
        } else {
            RerunAction::Satisfied
        };
    }
    if asks_before_rerun && !policy.interactive && last_success.is_some_and(is_recent) {
        return RerunAction::PolicySkip;
    }
    RerunAction::Run {
        reason: computed.description.clone(),
    }
}

#[cfg(test)]
mod tests;
