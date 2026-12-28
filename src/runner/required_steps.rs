//! Checks the steps named in `requires_passed` right before the step that needs them.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::{CheckResult, SatisfactionCondition};
use crate::config::interpolation::InterpolationContext;
use crate::snapshots::SnapshotStore;
use crate::state::{ChangedFiles, Fingerprint, FingerprintOutcome, StateStore};
use crate::steps::ResolvedStep;

use super::evidence::{CheckEvidence, ConfiguredConditions, Verdict};
use super::execution::default_answer;
use super::rerun_policy::RerunAction;
use super::result_reuse::ResultSession;
use super::run_progress::{InputsOfRun, StepVisit};
use super::satisfaction::{
    collect_named_check_results, counts_as_passed, decide_satisfaction, valid_recorded_pass,
    LatestResult, SatisfactionContext,
};
use super::skip_decision::{not_satisfied, RerunSettings};
use super::step_input_scope::StepInputScope;
use super::tool_lookup::ToolLookup;

mod advice;

pub use advice::RepeatedFlags;
use advice::{RunAdvice, UnblockingRun};

const MAX_NAMED_FILES: usize = 5;

/// Whether the steps that a step needs have passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequiredStepsVerdict {
    /// Every required step has a pass that still holds, or none is required.
    Met,
    /// These required steps are in the run and have to run first. One that ran while it
    /// was being checked does not run again, but the step needs another check.
    RunFirst(Vec<String>),
    /// The step cannot run.
    Blocked(RequiredStepsBlock),
}

/// Why a step cannot run, and how to change that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredStepsBlock {
    /// The required steps without a pass that still holds.
    pub unmet: Vec<UnmetStep>,
    /// What to run next, unless each of `unmet` says so itself.
    pub advice: Option<String>,
}

/// A required step without a pass that still holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmetStep {
    /// The name of the required step.
    pub step: String,
    /// What is wrong with it, as the rest of a sentence that starts with its name.
    pub cause: String,
}

impl RequiredStepsBlock {
    /// Describe the block for the user.
    ///
    /// ```
    /// use bivvy::runner::required_steps::{RequiredStepsBlock, UnmetStep};
    ///
    /// let block = RequiredStepsBlock {
    ///     unmet: vec![UnmetStep {
    ///         step: "lint".to_string(),
    ///         cause: "failed in this run".to_string(),
    ///     }],
    ///     advice: Some("run it with: bivvy run --only lint".to_string()),
    /// };
    ///
    /// assert_eq!(
    ///     block.message(),
    ///     "Blocked (required step 'lint' failed in this run; run it with: bivvy run --only lint)"
    /// );
    /// ```
    pub fn message(&self) -> String {
        let causes: Vec<String> = self
            .unmet
            .iter()
            .map(|unmet| format!("equired step '{}' {}", unmet.step, unmet.cause))
            .collect();
        let advice = self
            .advice
            .as_ref()
            .map(|advice| format!("; {advice}"))
            .unwrap_or_default();
        format!("Blocked (r{}{advice})", causes.join(". R"))
    }
}

/// Everything needed to check the steps that a step needs.
pub struct RequiredStepsCheck<'r, 's> {
    /// The results used by this run.
    pub session: &'r ResultSession<'s>,
    /// Values for the steps' variables.
    pub interpolation: &'r InterpolationContext,
    /// Baselines for change checks.
    pub snapshot_store: &'r mut SnapshotStore,
    /// When each step last succeeded, for the rerun window.
    pub state: Option<&'r StateStore>,
    /// Whether the user can be asked.
    pub interactive: bool,
    /// Looks for the tools of the required steps.
    pub tools: &'r dyn ToolLookup,
}

/// What the check at the start of each attempt needs besides the results of the run.
#[derive(Debug, Clone)]
pub struct StartCheck {
    /// When each step last succeeded, for the rerun window.
    pub state: Option<StateStore>,
    /// Whether the user can be asked.
    pub interactive: bool,
}

/// Why an attempt to run a step did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRefusal {
    /// These required steps have to run first.
    RunFirst(Vec<String>),
    /// The step cannot run.
    Blocked(RequiredStepsBlock),
}

impl fmt::Display for StartRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RunFirst(steps) => {
                write!(f, "These steps have to run first: {}", steps.join(", "))
            }
            Self::Blocked(block) => f.write_str(&block.message()),
        }
    }
}

impl From<StartRefusal> for RequiredStepsVerdict {
    fn from(refusal: StartRefusal) -> Self {
        match refusal {
            StartRefusal::RunFirst(steps) => Self::RunFirst(steps),
            StartRefusal::Blocked(block) => Self::Blocked(block),
        }
    }
}

impl RequiredStepsVerdict {
    /// Return why the step must not start, if it must not.
    pub fn refusal(self) -> Option<StartRefusal> {
        match self {
            Self::Met => None,
            Self::RunFirst(steps) => Some(StartRefusal::RunFirst(steps)),
            Self::Blocked(block) => Some(StartRefusal::Blocked(block)),
        }
    }
}

struct Standing {
    evidence: CheckEvidence,
    latest: LatestResult,
    context: SatisfactionContext,
    file_hashes: BTreeMap<String, String>,
}

impl Standing {
    fn counts(&self) -> bool {
        counts_as_passed(&self.evidence, &self.latest, &self.context)
    }

    fn problem(&self) -> String {
        valid_recorded_pass(&self.evidence, &self.latest, &self.context)
            .err()
            .unwrap_or_default()
    }
}

struct Unmet<'s> {
    step: &'s ResolvedStep,
    visit: StepVisit,
    standing: Standing,
}

impl<'s> RequiredStepsCheck<'_, 's> {
    /// Check every step in the `requires_passed` of `step`.
    ///
    /// A required step that was satisfied without running is asked to run once when
    /// its pass does not hold anymore. One that already ran never runs again.
    pub fn check(&mut self, step: &ResolvedStep) -> RequiredStepsVerdict {
        let session = self.session;
        let mut first = Vec::new();
        let mut unmet = Vec::new();
        let mut undefined = Vec::new();
        for name in session.required_steps(step) {
            let visit = session.progress().visit(&name);
            if matches!(visit, StepVisit::Requested | StepVisit::Running) {
                first.push(name);
                continue;
            }
            let Some(required) = session.step(&name) else {
                undefined.push(name);
                continue;
            };
            if visit == StepVisit::DryRun {
                continue;
            }
            let standing = self.standing(required);
            if standing.counts() {
                continue;
            }
            if visit == (StepVisit::Satisfied { again: false }) {
                first.push(name);
            } else {
                unmet.push(Unmet {
                    step: required,
                    visit,
                    standing,
                });
            }
        }
        if !unmet.is_empty() || !undefined.is_empty() {
            return RequiredStepsVerdict::Blocked(self.block(step, unmet, undefined));
        }
        if first.is_empty() {
            return RequiredStepsVerdict::Met;
        }
        for name in &first {
            session.progress().request(name);
        }
        RequiredStepsVerdict::RunFirst(first)
    }

    fn standing(&mut self, step: &ResolvedStep) -> Standing {
        let conditions = ConfiguredConditions::from_step(step);
        let named = self.named_check_results(step, &conditions);
        let evidence = self.evaluate(step, |evaluator| {
            CheckEvidence::evaluate(&conditions, evaluator, &named, &step.name)
        });
        let recorded = self
            .session
            .history(step, self.interpolation, false, self.tools);
        Standing {
            evidence,
            latest: recorded.latest,
            file_hashes: recorded.file_hashes,
            context: SatisfactionContext {
                current: recorded.current,
                last_run_here: recorded.last_run_here,
                conditions,
                reuse_allowed: self.session.allows_reuse(step),
                shares_passes: self.session.is_tree_mode(),
            },
        }
    }

    fn named_check_results(
        &mut self,
        step: &ResolvedStep,
        conditions: &ConfiguredConditions,
    ) -> HashMap<String, CheckResult> {
        let session = self.session;
        let mut results = HashMap::new();
        for condition in &conditions.satisfied_when {
            let SatisfactionCondition::Ref { check_ref } = condition else {
                continue;
            };
            let owner = session.owner_of_check(check_ref).unwrap_or(step);
            if let Some(check) = owner.execution.effective_check() {
                results.extend(self.evaluate(owner, |evaluator| {
                    collect_named_check_results(&owner.name, &check, evaluator)
                }));
            }
        }
        results
    }

    fn evaluate<T>(
        &mut self,
        step: &ResolvedStep,
        act: impl FnOnce(&mut CheckEvaluator<'_>) -> T,
    ) -> T {
        let session = self.session;
        let scope = StepInputScope {
            session,
            step,
            interpolation: self.interpolation,
            interactive: false,
            tools: self.tools,
        };
        let mut evaluator = CheckEvaluator::new(
            session.project_root(),
            self.interpolation,
            self.snapshot_store,
        )
        .with_step(&step.name)
        .with_step_inputs(&step.inputs)
        .with_input_scope(&scope)
        .with_search_path(session.check_search_path(step))
        .with_command_observer(session);
        if let Some(workflow_name) = session.workflow_name() {
            evaluator = evaluator.with_workflow(workflow_name);
        }
        act(&mut evaluator)
    }

    fn block(
        &mut self,
        step: &ResolvedStep,
        unmet: Vec<Unmet<'s>>,
        undefined: Vec<String>,
    ) -> RequiredStepsBlock {
        let mut shared = UnblockingRun::default();
        let mut described: Vec<UnmetStep> = undefined
            .into_iter()
            .map(|step| UnmetStep {
                step,
                cause: "is not defined; add it to steps or remove it from requires_passed"
                    .to_string(),
            })
            .collect();
        for unmet in &unmet {
            let mut cause = self.cause(unmet);
            let allowed_in = self.session.other_environments(unmet.step);
            if let Some(environment) = allowed_in.first() {
                let mut own = UnblockingRun::default();
                self.add_to_run(&mut own, unmet);
                let advice = self.advice(step).describe(&own, Some(environment));
                cause = format!("{cause}; {advice}");
            } else {
                self.add_to_run(&mut shared, unmet);
            }
            described.push(UnmetStep {
                step: unmet.step.name.clone(),
                cause,
            });
        }
        RequiredStepsBlock {
            unmet: described,
            advice: (!shared.is_empty()).then(|| self.advice(step).describe(&shared, None)),
        }
    }

    fn advice<'d>(&self, dependent: &'d ResolvedStep) -> RunAdvice<'d>
    where
        's: 'd,
    {
        RunAdvice {
            dependent: &dependent.name,
            workflow_name: self.session.workflow_name(),
            flags: self.session.repeated_flags(),
        }
    }

    fn add_to_run(&mut self, run: &mut UnblockingRun, unmet: &Unmet<'s>) {
        let session = self.session;
        let step = unmet.step;
        let is_in_workflow = session.is_in_workflow(&step.name);
        let has_question = step
            .output
            .prompts
            .iter()
            .any(|prompt| self.interpolation.resolve(&prompt.key).is_none());
        let is_in_run = unmet.visit != StepVisit::NotReached;
        let pass_belongs_to_run = !is_in_workflow && session.workflow_changes_results(&step.name);

        run.needs_dependent |= is_in_run || has_question || pass_belongs_to_run;
        run.asks |= self.unanswered_question(unmet).is_some();
        run.leaves_workflow |= !is_in_workflow;
        for earlier in self.unmet_requirements_of(step) {
            run.leaves_workflow |= !session.is_in_workflow(&earlier);
            run.add(&earlier);
        }
        run.add_with_force(
            &step.name,
            !self.would_run(unmet, false),
            !self.would_run(unmet, true),
        );
    }

    fn would_run(&self, unmet: &Unmet<'_>, is_required: bool) -> bool {
        let standing = &unmet.standing;
        let mut computed =
            decide_satisfaction(&standing.evidence, &standing.latest, &standing.context);
        if is_required && computed.satisfied {
            computed = not_satisfied(standing.problem());
        }
        let settings = RerunSettings {
            step: unmet.step,
            step_overrides: self.session.step_overrides(),
            state: self.state,
            interactive: self.interactive,
            tree_mode: self.session.is_tree_mode(),
        };
        matches!(
            settings.action(&computed, &standing.context),
            RerunAction::Run { .. }
        )
    }

    fn unmet_requirements_of(&mut self, step: &ResolvedStep) -> Vec<String> {
        let session = self.session;
        let mut unmet: Vec<String> = Vec::new();
        let mut waiting = session.required_steps(step);
        while let Some(name) = waiting.pop() {
            let Some(required) = session.step(&name).filter(|_| !unmet.contains(&name)) else {
                continue;
            };
            if !self.standing(required).counts() {
                waiting.extend(session.required_steps(required));
                unmet.push(name);
            }
        }
        unmet.reverse();
        unmet
    }

    fn unanswered_question<'u>(&self, unmet: &'u Unmet<'_>) -> Option<&'u str> {
        if unmet.standing.context.current.is_some() {
            return None;
        }
        unmet
            .step
            .output
            .prompts
            .iter()
            .find(|prompt| {
                self.interpolation.resolve(&prompt.key).is_none()
                    && default_answer(prompt).is_none()
            })
            .map(|prompt| prompt.key.as_str())
    }

    fn cause(&self, unmet: &Unmet<'_>) -> String {
        let cause = match &unmet.visit {
            StepVisit::Failed => "failed in this run and has to be fixed first",
            StepVisit::Cancelled => "was cancelled in this run",
            StepVisit::Blocked => "was blocked in this run and has to be unblocked first",
            StepVisit::Declined => "was not run because you declined it",
            StepVisit::PolicySkipped => {
                "was not run because prompt_on_rerun is set and nobody can be asked"
            }
            StepVisit::Passed(inputs) => return cause_after_a_pass(inputs, &unmet.standing),
            StepVisit::NotReached
            | StepVisit::Requested
            | StepVisit::Running
            | StepVisit::Satisfied { .. }
            | StepVisit::DryRun
            | StepVisit::NotRecorded => return self.cause_without_a_run(unmet),
        };
        cause.to_string()
    }

    fn cause_without_a_run(&self, unmet: &Unmet<'_>) -> String {
        if let Some(question) = self.unanswered_question(unmet) {
            return format!("asks for '{question}', which has no default answer");
        }
        let problem = unmet.standing.problem();
        match self.session.other_environments(unmet.step) {
            [] => format!("has no valid pass: {problem}"),
            [environment] => format!(
                "only runs in the environment {environment} and has no valid pass: {problem}"
            ),
            environments => format!(
                "only runs in the environments {} and has no valid pass: {problem}",
                environments.join(", ")
            ),
        }
    }
}

const OTHER_INPUTS: &str = "such as an environment variable or the output of a result_key command";

fn cause_after_a_pass(inputs: &InputsOfRun, now: &Standing) -> String {
    let (end, end_files) = match (&inputs.start, &inputs.end) {
        (FingerprintOutcome::Unknown { reason }, _)
        | (_, FingerprintOutcome::Unknown { reason }) => {
            return format!("ran, but its result could not be checked: {reason}");
        }
        (
            FingerprintOutcome::Known {
                fingerprint: start,
                file_hashes: start_files,
            },
            FingerprintOutcome::Known {
                fingerprint: end,
                file_hashes: end_files,
            },
        ) => {
            if start != end {
                return match changed_files(start_files, end_files) {
                    Some(files) => {
                        format!("ran, but its input files changed while it ran: {files}")
                    }
                    None => format!(
                        "ran, but something other than its input files changed while it ran, {OTHER_INPUTS}"
                    ),
                };
            }
            (end, end_files)
        }
    };
    format!(
        "passed in this run, but {}",
        change_since(end, end_files, now)
    )
}

fn change_since(end: &Fingerprint, end_files: &BTreeMap<String, String>, now: &Standing) -> String {
    match &now.context.current {
        None => format!("its inputs can't be compared anymore: {}", now.problem()),
        Some(current) if current != end => match changed_files(end_files, &now.file_hashes) {
            Some(files) => format!("its input files changed afterwards: {files}"),
            None => {
                format!("something other than its input files changed afterwards, {OTHER_INPUTS}")
            }
        },
        Some(_) => match (now.evidence.decided_by, now.evidence.verdict) {
            (Some(field), Verdict::Failed) => format!(
                "its {} no longer passes: {}",
                field.name(),
                now.evidence.description
            ),
            _ => now.problem(),
        },
    }
}

fn changed_files(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Option<ChangedFiles> {
    ChangedFiles::between(before, after, MAX_NAMED_FILES)
}
