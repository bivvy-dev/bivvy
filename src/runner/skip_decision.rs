//! The one decision about skipping a step, used by every runner.

use std::collections::HashMap;

use chrono::{DateTime, Utc};

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::CheckResult;
use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::state::satisfaction::{SatisfactionEvidence, SatisfactionSource};
use crate::state::{LastRunOutcome, StateStore};
use crate::steps::{ResolvedStep, StepResult};

use super::decision::{effective_prompt_on_rerun, effective_set_rerun_window, SkipReason};
use super::evidence::{CheckEvidence, ConfiguredConditions};
use super::rerun_policy::{apply_rerun_policy, RerunAction, RerunPolicy};
use super::result_reuse::{RecordedHistory, ResultSession};
use super::run_progress::StepVisit;
use super::satisfaction::{
    decide_satisfaction, valid_recorded_pass, ComputedSatisfaction, LatestResult,
    SatisfactionBasis, SatisfactionContext,
};
use super::tool_lookup::ToolLookup;

/// Where a step's recorded results come from.
#[derive(Clone, Copy)]
pub struct StepHistory<'a> {
    /// The results used by this run.
    pub session: &'a ResultSession<'a>,
    /// Looks for the tools the step requires.
    pub tools: &'a dyn ToolLookup,
}

/// Everything about a step that decides whether it is skipped.
pub struct SkipInputs<'a> {
    /// The step.
    pub step: &'a ResolvedStep,
    /// The effective workflow overrides of each step.
    pub step_overrides: &'a HashMap<String, StepOverride>,
    /// Values for the step's variables.
    pub interpolation: &'a InterpolationContext,
    /// Results that `ref` conditions point to.
    pub named_check_results: &'a HashMap<String, CheckResult>,
    /// The step's recorded results.
    pub history: Option<StepHistory<'a>>,
    /// When the step last succeeded, for the rerun window.
    pub state: Option<&'a StateStore>,
    /// Whether the user can be asked.
    pub interactive: bool,
}

impl SkipInputs<'_> {
    fn history_with_default_answers(&self) -> Option<RecordedHistory> {
        let history = self
            .history
            .filter(|_| self.interactive && !self.step.output.prompts.is_empty())?;
        let session = history.session;
        Some(session.history(self.step, self.interpolation, false, history.tools))
    }
}

/// Whether a step is satisfied, and what to do with it.
pub struct SkipDecision {
    /// Whether and why the step is satisfied.
    pub computed: ComputedSatisfaction,
    /// What to do with the step.
    pub action: RerunAction,
}

impl SkipDecision {
    /// Return whether a recorded pass is why the step is satisfied.
    pub fn is_from_history(&self) -> bool {
        self.computed.satisfied && self.computed.basis == SatisfactionBasis::RecordedResult
    }

    /// Return how to remember a step that is not run.
    pub fn visit(&self) -> StepVisit {
        match self.action {
            RerunAction::PolicySkip => StepVisit::PolicySkipped,
            _ => StepVisit::Satisfied { again: false },
        }
    }

    /// Return the result of a step that is not run, or `None` when it runs.
    pub fn skipped_result(&self, step_name: &str) -> Option<StepResult> {
        let reason = match self.action {
            RerunAction::Run { .. } => return None,
            RerunAction::Satisfied | RerunAction::Ask => self.computed.description.as_str(),
            RerunAction::PolicySkip => SkipReason::PromptPolicy.message(),
        };
        let result = StepResult::skipped(step_name, CheckResult::passed(reason));
        Some(if self.computed.satisfied {
            result.with_satisfied_by(self.computed.basis.into())
        } else {
            result
        })
    }
}

/// Decide whether a step is skipped.
///
/// Recorded results are only read when the step's own conditions do not decide, or a
/// later step in the run needs this one to have passed. In that case passing
/// conditions alone do not skip it.
pub fn decide_skip(inputs: &SkipInputs<'_>, evaluator: &mut CheckEvaluator<'_>) -> SkipDecision {
    let step = inputs.step;
    let session = inputs.history.map(|history| history.session);
    let conditions = ConfiguredConditions::from_step(step);
    let evidence = CheckEvidence::evaluate(
        &conditions,
        evaluator,
        inputs.named_check_results,
        &step.name,
    );
    let is_required = session.is_some_and(|session| session.is_required(&step.name));
    let recorded = match inputs.history {
        _ if evidence.decides_alone() && !is_required => {
            RecordedHistory::none("recorded results are not needed")
        }
        Some(history) => history.session.look_up(
            step,
            inputs.interpolation,
            inputs.interactive,
            history.tools,
        ),
        None => RecordedHistory::none("recorded results are not available"),
    };
    let context = SatisfactionContext {
        current: recorded.current,
        last_run_here: recorded.last_run_here,
        conditions,
        reuse_allowed: session.is_none_or(|session| session.allows_reuse(step)),
        shares_passes: session.is_some_and(ResultSession::is_tree_mode),
    };
    let computed = decide_satisfaction(&evidence, &recorded.latest, &context);
    let computed = if is_required {
        with_requirement(inputs, computed, &evidence, &recorded.latest, &context)
    } else {
        computed
    };
    let settings = RerunSettings {
        step,
        step_overrides: inputs.step_overrides,
        state: inputs.state,
        interactive: inputs.interactive,
        tree_mode: session.is_some_and(ResultSession::is_tree_mode),
    };
    let action = settings.action(&computed, &context);
    let decision = SkipDecision { computed, action };
    let is_reused = matches!(decision.action, RerunAction::Satisfied | RerunAction::Ask)
        && decision.is_from_history();
    if let (true, Some(session), Some(current)) = (is_reused, session, &context.current) {
        session.mark_used(step, current);
    }
    decision
}

/// Take into account that a later step needs this one to have passed.
fn with_requirement(
    inputs: &SkipInputs<'_>,
    computed: ComputedSatisfaction,
    evidence: &CheckEvidence,
    latest: &LatestResult,
    context: &SatisfactionContext,
) -> ComputedSatisfaction {
    let needed = |problem: &str| format!("a later step needs it to have passed: {problem}");
    let is_satisfied_by_conditions =
        computed.satisfied && computed.basis != SatisfactionBasis::RecordedResult;
    if is_satisfied_by_conditions {
        let problem = match inputs.history_with_default_answers() {
            Some(recorded) => {
                let context = SatisfactionContext {
                    current: recorded.current,
                    last_run_here: recorded.last_run_here,
                    ..context.clone()
                };
                valid_recorded_pass(evidence, &recorded.latest, &context).err()
            }
            None => valid_recorded_pass(evidence, latest, context).err(),
        };
        return problem.map_or(computed, |problem| not_satisfied(needed(&problem)));
    }
    let was_requested = inputs.history.is_some_and(|history| {
        history.session.progress().visit(&inputs.step.name) == StepVisit::Requested
    });
    if was_requested && !computed.satisfied {
        return ComputedSatisfaction {
            description: needed(&computed.description),
            ..computed
        };
    }
    computed
}

/// Return that a step has no recorded pass it can be skipped for, because of `problem`.
pub(super) fn not_satisfied(problem: String) -> ComputedSatisfaction {
    ComputedSatisfaction {
        satisfied: false,
        basis: SatisfactionBasis::RecordedResult,
        source: SatisfactionSource::NeverEvaluated,
        evidence: SatisfactionEvidence::None,
        description: problem,
    }
}

/// The settings and history that decide about running a step again.
pub(super) struct RerunSettings<'a> {
    pub step: &'a ResolvedStep,
    pub step_overrides: &'a HashMap<String, StepOverride>,
    pub state: Option<&'a StateStore>,
    pub interactive: bool,
    pub tree_mode: bool,
}

impl RerunSettings<'_> {
    /// Decide what to do with the step once it is known whether it is satisfied.
    pub(super) fn action(
        &self,
        computed: &ComputedSatisfaction,
        context: &SatisfactionContext,
    ) -> RerunAction {
        let name = &self.step.name;
        let policy = RerunPolicy {
            set_window: effective_set_rerun_window(self.step, name, self.step_overrides),
            prompt_on_rerun: effective_prompt_on_rerun(self.step, name, self.step_overrides),
            interactive: self.interactive,
            tree_mode: self.tree_mode,
        };
        apply_rerun_policy(computed, self.usable_success(context), &policy)
    }

    fn usable_success(&self, context: &SatisfactionContext) -> Option<DateTime<Utc>> {
        let last_outcome = context.last_run_here.as_ref().map(|run| run.outcome);
        let is_unfinished = matches!(
            last_outcome,
            Some(LastRunOutcome::Running | LastRunOutcome::Cancelled)
        );
        if is_unfinished || !context.reuse_allowed {
            return None;
        }
        self.state?.get_step(&self.step.name)?.last_successful_run()
    }
}
