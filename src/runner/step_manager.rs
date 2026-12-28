//! Step-level execution manager.
//!
//! Owns step state and handles step execution, prompts, error blocks,
//! and step-level UI output. Extracted from `orchestrate.rs` to separate
//! step-level concerns from workflow-level orchestration.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::{Check, CheckResult};
use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::error::{BivvyError, Result};
use crate::logging::{BehaviorFlags, BivvyEvent, DecisionTrace, EventBus, StepOutcomeKind};
use crate::requirements::checker::GapChecker;
use crate::requirements::installer::{GapsOutcome, InstallerContext};
use crate::requirements::status::GapResult;
use crate::snapshots::SnapshotStore;
use crate::state::satisfaction::{SatisfactionCache, SatisfactionRecord};
use crate::state::StateStore;
use crate::steps::{ResolvedStep, StepResult, StepStatus};
use crate::ui::theme::BivvyTheme;
use crate::ui::{Prompt, PromptOption, PromptType, StatusKind, UserInterface};

use super::decision::{BlockReason, SkipReason, StepDecision};
use super::diagnostic;
use super::display::StepDisplay;
use super::engine::{self, EngineContext, EvaluationResult};
use super::execution::{
    config_prompt_to_ui_prompt, default_answer, execute_step_with_recovery, step_masker,
    StepIdentity, StepRunDiagnostics, StepRunEnv, StepRunFlags, StepRunUi,
};
use super::json_report::BlockReasonKind;
use super::patterns::StepContext;
use super::prerequisites::{block_reason, gaps_of, precondition_needs_tools, provide};
use super::required_steps::{
    RequiredStepsBlock, RequiredStepsCheck, RequiredStepsVerdict, StartCheck, StartRefusal,
};
use super::result_reuse::ResultSession;
use super::run_progress::StepVisit;
use super::run_slots::RunSlotsPolicy;
use super::satisfaction;
use super::skip_decision::StepHistory;
use super::step_input_scope::StepInputScope;
use super::tool_lookup::{StepTools, ToolLookup, ToolsOnDemand};

/// Options passed from the workflow layer to control step execution.
pub(super) struct StepExecutionOptions<'a> {
    pub dry_run: bool,
    pub interactive: bool,
    pub diagnostic_funnel: bool,
    pub project_root: &'a Path,
    pub workflow_name: Option<&'a str>,
    pub log_path: Option<&'a Path>,
    /// YAML-defined env (settings + workflow), pre-merged in priority order.
    /// Step-level env layers and the process environment are applied on top.
    pub base_env: &'a HashMap<String, String>,
    pub force_steps: &'a HashSet<String>,
    pub force_all: bool,
    pub provided_requirements: &'a HashSet<String>,
    pub after_always: bool,
    pub secret_patterns: &'a [String],
    pub run_slots: Option<&'a RunSlotsPolicy>,
    pub results: &'a ResultSession<'a>,
    pub installer: &'a InstallerContext,
    /// Whether to show why each step runs.
    pub show_run_reasons: bool,
}

impl StepExecutionOptions<'_> {
    /// Whether the named step should be forced (workflow-wide or by name).
    pub(super) fn should_force(&self, step_name: &str) -> bool {
        self.force_all || self.force_steps.contains(step_name)
    }
}

/// Why a step was skipped at runtime.
///
/// This lets the workflow layer categorize skips without inspecting
/// `StepResult` internals — per-step classification stays in StepManager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SkipCategory {
    /// Check passed — step is already satisfied.
    Satisfied,
    /// Dependency was skipped by user, so this step was transitively skipped.
    DependencySkipped,
    /// User actively declined a prompt (autorun, confirm, sensitive).
    UserDeclined,
    /// User chose to skip during recovery after a failure.
    /// Unlike `UserDeclined`, this does NOT block dependents — the user
    /// explicitly chose to continue past the failure.
    RecoverySkipped,
    /// The step is not satisfied, but `prompt_on_rerun` kept it from running.
    PolicySkipped,
    /// Other skip reason (generic fallback from engine).
    Other,
}

/// Read-only snapshot of workflow-wide state that step execution may consult.
pub(super) struct WorkflowSnapshot<'a> {
    pub steps: &'a HashMap<String, ResolvedStep>,
    pub results: &'a [StepResult],
    pub failed_steps: &'a HashSet<String>,
    pub blocked_steps: &'a HashSet<String>,
    pub user_skipped_steps: &'a HashSet<String>,
    pub satisfied_steps: &'a HashSet<String>,
}

/// Mutable execution state threaded through step execution.
pub(super) struct StepExecState<'a, 'g> {
    pub context: &'a mut InterpolationContext,
    pub step_overrides: &'a HashMap<String, StepOverride>,
    pub gap_checker: &'a mut Option<&'g mut GapChecker<'g>>,
    pub snapshot_store: &'a mut SnapshotStore,
    pub state: Option<&'a StateStore>,
    pub satisfaction_cache: &'a mut SatisfactionCache,
    pub named_check_results: &'a mut HashMap<String, CheckResult>,
}

impl<'g> StepExecState<'_, 'g> {
    fn reborrow(&mut self) -> StepExecState<'_, 'g> {
        StepExecState {
            context: self.context,
            step_overrides: self.step_overrides,
            gap_checker: self.gap_checker,
            snapshot_store: self.snapshot_store,
            state: self.state,
            satisfaction_cache: self.satisfaction_cache,
            named_check_results: self.named_check_results,
        }
    }
}

/// Bundled UI channels for step execution.
pub(super) struct StepRunChannels<'a> {
    pub ui: &'a mut dyn UserInterface,
    pub step_display: &'a mut dyn StepDisplay,
    pub event_bus: &'a mut EventBus,
}

/// The action taken by a step during execution, returned to the workflow layer.
pub(super) enum StepAction {
    /// Step executed successfully.
    Completed(StepResult),
    /// Step was skipped at runtime, with the reason categorized.
    Skipped(StepResult, SkipCategory),
    /// Step failed.
    Failed(StepResult),
    /// Step was blocked (dependency failed, precondition failed, etc.).
    Blocked {
        reason_kind: BlockReasonKind,
        message: String,
    },
    /// Step was blocked because another active run holds the worktree lock.
    RunLocked { message: String },
    /// User chose to abort the workflow.
    Aborted(StepResult),
    /// Step was cancelled while running.
    Cancelled(StepResult),
}

impl StepAction {
    /// Note in `session` what happened to the step called `step_name`.
    pub(super) fn note_in(&self, session: &ResultSession<'_>, step_name: &str, dry_run: bool) {
        let progress = session.progress();
        let visit = match self {
            Self::Completed(_) if dry_run => StepVisit::DryRun,
            Self::Completed(_) => return progress.note_attempt_over(step_name, true),
            Self::Failed(_) | Self::Aborted(_) | Self::Cancelled(_) => {
                return progress.note_attempt_over(step_name, false)
            }
            Self::Skipped(_, category) => match category {
                SkipCategory::Satisfied => StepVisit::Satisfied { again: false },
                SkipCategory::PolicySkipped => StepVisit::PolicySkipped,
                SkipCategory::UserDeclined => StepVisit::Declined,
                SkipCategory::RecoverySkipped => {
                    return progress.note_attempt_over(step_name, false)
                }
                SkipCategory::DependencySkipped | SkipCategory::Other => StepVisit::Blocked,
            },
            Self::Blocked { .. } | Self::RunLocked { .. } => StepVisit::Blocked,
        };
        progress.note(step_name, visit);
    }
}

/// What a step's turn came to.
pub(super) enum StepTurn {
    /// These steps have to run before this one gets another turn.
    RunFirst(Vec<String>),
    /// The step is done.
    Done(Box<StepAction>),
}

/// How a blocked step's header is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HeaderPlacement {
    WithStatus,
    BeforeStatus,
    AlreadyShown,
}

impl HeaderPlacement {
    fn for_new_block(emit_header_before_run: bool) -> Self {
        if emit_header_before_run {
            Self::BeforeStatus
        } else {
            Self::WithStatus
        }
    }

    fn show_with(self, header: &str, status_line: &str, step_display: &mut dyn StepDisplay) {
        match self {
            Self::WithStatus => step_display.message(&format!("{header}\n{status_line}")),
            Self::BeforeStatus => {
                step_display.message(header);
                step_display.message(status_line);
            }
            Self::AlreadyShown => step_display.message(status_line),
        }
    }
}

/// What a step has shown and asked so far.
struct StepDialog {
    header: HeaderPlacement,
    agreed_to: Option<String>,
}

impl StepDialog {
    fn show_header(&mut self, step_header: &str, step_display: &mut dyn StepDisplay) {
        if self.header != HeaderPlacement::AlreadyShown {
            step_display.message(step_header);
            self.header = HeaderPlacement::AlreadyShown;
        }
    }
}

/// Outcome of the pre-execution evaluation phase for a step.
pub(super) enum PreparedStep {
    /// These steps have to run before this one gets another turn.
    RunFirst(Vec<String>),
    /// Step requires an interactive prompt and was deferred while concurrent steps are running.
    DeferredForPrompt,
    /// Step completed without executing a command (blocked, auto-satisfied, or skipped).
    Finished(Box<StepAction>),
    /// Step is ready to run its command.
    ReadyToRun(Box<ReadyStep>),
}

/// What is needed to run a step that was decided to run.
pub(super) struct ReadyStep {
    pub needs_force: bool,
    pub run_reason: Option<String>,
    /// The line below the header that says why the step runs, when it is shown.
    pub reason_line: Option<String>,
    pub tools: StepTools,
    pub start_check: Option<StartCheck>,
}

/// Manages the execution of a single step within a workflow.
///
/// Handles step-level concerns: printing step headers, evaluating checks,
/// showing prompts, executing the step command, and handling recovery.
/// Does NOT know about workflow state, progress bars, or summaries.
pub(super) struct StepManager<'a> {
    step: &'a ResolvedStep,
    step_name: &'a str,
    index: usize,
    total: usize,
    theme: &'a BivvyTheme,
}

impl<'a> StepManager<'a> {
    /// Create a new StepManager for a specific step.
    pub fn new(
        step: &'a ResolvedStep,
        step_name: &'a str,
        index: usize,
        total: usize,
        theme: &'a BivvyTheme,
    ) -> Self {
        Self {
            step,
            step_name,
            index,
            total,
            theme,
        }
    }

    /// Format the step number string, e.g., `[1/7]`.
    pub(super) fn step_number(&self) -> String {
        format!("[{}/{}]", self.index + 1, self.total)
    }

    /// Compute the indentation width that aligns content under the step name.
    pub(super) fn step_indent(&self) -> usize {
        self.step_number().len() + 1
    }

    /// Compute the indentation padding string.
    pub(super) fn step_pad(&self) -> String {
        " ".repeat(self.step_indent())
    }

    /// Format the step display line with optional title.
    pub(super) fn step_header_text(&self) -> String {
        let step_number = self.step_number();
        let step_header = format!(
            "{} {}",
            self.theme.step_number.apply_to(&step_number),
            self.theme.step_title.apply_to(self.step_name)
        );
        if self.step_name == self.step.title {
            step_header
        } else {
            format!(
                "{} {} {}",
                step_header,
                self.theme.dim.apply_to("—"),
                self.theme.dim.apply_to(&self.step.title)
            )
        }
    }

    fn reason_line(&self, reason: &str) -> String {
        let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = format!("Reason: {reason}");
        format!("{}{}", self.step_pad(), self.theme.dim.apply_to(line))
    }

    /// Collect the step's named check results and decide what to do with it.
    fn evaluate(
        &self,
        opts: &StepExecutionOptions<'_>,
        exec_state: StepExecState<'_, '_>,
        snapshot: &WorkflowSnapshot<'_>,
        required_steps_block: Option<&RequiredStepsBlock>,
    ) -> EvaluationResult {
        let StepExecState {
            context,
            step_overrides,
            gap_checker,
            snapshot_store,
            state,
            satisfaction_cache,
            named_check_results,
        } = exec_state;
        if opts.dry_run && required_steps_block.is_none() {
            return EvaluationResult {
                decision: StepDecision::AutoRun,
                reason: "dry run".to_string(),
                satisfaction: None,
                run_reason: None,
            };
        }
        let tools = ToolsOnDemand::new(opts.results, gap_checker.as_deref_mut());
        if !opts.dry_run {
            named_check_results.extend(self.named_check_results(
                opts,
                context,
                snapshot_store,
                &tools,
            ));
        }
        let mut engine_ctx = EngineContext {
            steps: snapshot.steps,
            project_root: opts.project_root,
            interpolation: context,
            snapshot_store,
            state,
            step_overrides,
            force: opts.force_steps,
            force_all: opts.force_all,
            named_check_results,
            satisfaction_cache,
            evaluated: HashMap::new(),
            failed_steps: snapshot.failed_steps,
            blocked_steps: snapshot.blocked_steps,
            user_skipped_steps: snapshot.user_skipped_steps,
            satisfied_steps: snapshot.satisfied_steps,
            workflow_name: opts.workflow_name,
            history: Some(StepHistory {
                session: opts.results,
                tools: &tools,
            }),
            interactive: opts.interactive,
            required_steps_block,
        };
        let result = engine::evaluate_step(self.step_name, &mut engine_ctx);
        let masker = step_masker(
            self.step,
            opts.project_root,
            context,
            opts.base_env,
            &opts.results.process_env(),
            opts.secret_patterns,
        );
        result.masked_with(&masker)
    }

    fn named_check_results(
        &self,
        opts: &StepExecutionOptions<'_>,
        context: &InterpolationContext,
        snapshot_store: &mut SnapshotStore,
        tools: &dyn ToolLookup,
    ) -> HashMap<String, CheckResult> {
        let Some(check) = self
            .step
            .execution
            .effective_check()
            .filter(Check::has_named_checks)
        else {
            return HashMap::new();
        };
        let scope = StepInputScope {
            session: opts.results,
            step: self.step,
            interpolation: context,
            interactive: opts.interactive,
            tools,
        };
        let mut evaluator = CheckEvaluator::new(opts.project_root, context, snapshot_store)
            .with_step(self.step_name)
            .with_step_inputs(&self.step.inputs)
            .with_input_scope(&scope)
            .with_search_path(opts.results.check_search_path(self.step))
            .with_command_observer(opts.results);
        if let Some(workflow_name) = opts.workflow_name {
            evaluator = evaluator.with_workflow(workflow_name);
        }
        satisfaction::collect_named_check_results(self.step_name, &check, &mut evaluator)
    }

    /// Return the tools the step is missing, if it needs them for what was decided.
    fn needed_gaps(
        &self,
        opts: &StepExecutionOptions<'_>,
        checker: Option<&mut GapChecker<'_>>,
        evaluated: &EvaluationResult,
    ) -> Vec<GapResult> {
        let is_for_precondition = evaluated.is_blocked_by_precondition();
        if opts.dry_run || !(is_for_precondition || evaluated.will_run()) {
            return Vec::new();
        }
        let gaps = gaps_of(self.step, checker, opts.provided_requirements);
        if is_for_precondition && !precondition_needs_tools(self.step, &gaps) {
            return Vec::new();
        }
        gaps
    }

    /// Decide about the step without showing anything, or return `None` when the user
    /// has to be asked something first.
    fn evaluate_unless_asking(
        &self,
        opts: &StepExecutionOptions<'_>,
        mut exec_state: StepExecState<'_, '_>,
        snapshot: &WorkflowSnapshot<'_>,
        required_steps_block: Option<&RequiredStepsBlock>,
    ) -> Option<EvaluationResult> {
        let mut scratch_cache = SatisfactionCache::empty(std::path::PathBuf::new());
        let evaluated = self.evaluate(
            opts,
            StepExecState {
                satisfaction_cache: &mut scratch_cache,
                ..exec_state.reborrow()
            },
            snapshot,
            required_steps_block,
        );
        let has_question = self
            .step
            .output
            .prompts
            .iter()
            .any(|prompt| exec_state.context.resolve(&prompt.key).is_none());
        let asks = match evaluated.decision {
            StepDecision::Prompt { .. } => true,
            StepDecision::AutoRun | StepDecision::Run => has_question,
            StepDecision::Skip { .. } | StepDecision::Block { .. } => false,
        };
        let checker = exec_state.gap_checker.as_deref_mut();
        if asks || !self.needed_gaps(opts, checker, &evaluated).is_empty() {
            return None;
        }
        if let Some(computed) = evaluated.satisfaction.as_ref() {
            if computed.satisfied {
                exec_state.satisfaction_cache.store(
                    self.step_name,
                    SatisfactionRecord {
                        satisfied: true,
                        source: computed.source.clone(),
                        recorded_at: chrono::Utc::now(),
                        evidence: computed.evidence.clone(),
                        config_hash: None,
                        step_hash: None,
                    },
                );
            }
        }
        Some(evaluated)
    }

    /// Provide `gaps`, and let the rest of the run find what was activated.
    fn provide_tools(
        &self,
        opts: &StepExecutionOptions<'_>,
        gaps: &[GapResult],
        checker: Option<&mut GapChecker<'_>>,
        ui: &mut dyn UserInterface,
        event_bus: &mut EventBus,
    ) -> Result<GapsOutcome> {
        let Some(checker) = checker.filter(|_| !gaps.is_empty()) else {
            return Ok(GapsOutcome::Ready { changed: false });
        };
        let outcome = provide(gaps, checker, ui, opts.interactive, opts.installer);
        opts.results
            .use_activated_folders(checker.activated_folders());
        opts.results.files_may_have_changed();
        let outcome = outcome?;
        if matches!(outcome, GapsOutcome::Unmet(_)) {
            for gap in gaps {
                event_bus.emit(&BivvyEvent::RequirementGap {
                    name: self.step_name.to_string(),
                    requirement: gap.requirement.clone(),
                    status: format!("{:?}", gap.status),
                });
            }
        }
        Ok(outcome)
    }

    /// Act on a decision. Returns what came of the step, or `None` when it has to run.
    fn settle(
        &self,
        opts: &StepExecutionOptions<'_>,
        evaluated: &EvaluationResult,
        dialog: &mut StepDialog,
        channels: StepRunChannels<'_>,
    ) -> Result<Option<StepAction>> {
        let StepRunChannels {
            ui,
            step_display,
            event_bus,
        } = channels;
        let step_pad = self.step_pad();
        let step_header = self.step_header_text();
        let action = match &evaluated.decision {
            StepDecision::Block { reason } => self.handle_block(
                reason,
                &step_header,
                &step_pad,
                event_bus,
                step_display,
                dialog.header,
            ),
            StepDecision::Skip {
                reason: SkipReason::AutoSatisfied,
            } => self.handle_auto_satisfied(
                evaluated,
                &step_header,
                &step_pad,
                self.needs_force(opts),
                event_bus,
                step_display,
                dialog.header,
            )?,
            StepDecision::Skip { reason } => {
                self.handle_skip(reason, &step_header, event_bus, step_display, dialog.header)
            }
            StepDecision::Prompt { prompt_key } => {
                if dialog.header == HeaderPlacement::BeforeStatus || opts.interactive {
                    dialog.show_header(&step_header, step_display);
                }
                if !opts.interactive || dialog.agreed_to.as_ref() == Some(prompt_key) {
                    return Ok(None);
                }
                let outcome = self.handle_prompt(
                    prompt_key,
                    evaluated,
                    &step_pad,
                    event_bus,
                    ui,
                    step_display,
                )?;
                opts.results.files_may_have_changed();
                dialog.agreed_to = outcome.is_none().then(|| prompt_key.clone());
                return Ok(outcome);
            }
            StepDecision::AutoRun | StepDecision::Run => {
                if dialog.header == HeaderPlacement::BeforeStatus {
                    dialog.show_header(&step_header, step_display);
                }
                return Ok(None);
            }
        };
        Ok(Some(action))
    }

    fn needs_force(&self, opts: &StepExecutionOptions<'_>) -> bool {
        opts.should_force(self.step_name) || self.step.behavior.force
    }

    /// Handle a step that is not run for another reason than being satisfied.
    fn handle_skip(
        &self,
        reason: &SkipReason,
        step_header: &str,
        event_bus: &mut EventBus,
        step_display: &mut dyn StepDisplay,
        header: HeaderPlacement,
    ) -> StepAction {
        let status_line = format!(
            "{}{}",
            self.step_pad(),
            StatusKind::Skipped.format(self.theme, reason.message())
        );
        header.show_with(step_header, &status_line, step_display);
        event_bus.emit(&BivvyEvent::StepSkipped {
            name: self.step_name.to_string(),
            reason: reason.message().to_string(),
        });
        event_bus.emit(&BivvyEvent::StepOutcome {
            name: self.step_name.to_string(),
            outcome: skip_reason_to_outcome(reason),
            detail: Some(reason.message().to_string()),
            duration_ms: None,
        });
        let category = match reason {
            SkipReason::PromptPolicy => SkipCategory::PolicySkipped,
            _ => SkipCategory::Other,
        };
        StepAction::Skipped(
            StepResult::skipped(&self.step.name, CheckResult::passed(reason.message())),
            category,
        )
    }

    /// Run pre-execution checks, decision engine evaluation, and prompts.
    ///
    /// Bivvy looks for a step's tools when it compares recorded results, when the step is
    /// going to run, and when its precondition can't pass without them. Missing tools are
    /// only offered, activated or reported in the last two cases. After an install or an
    /// activation the step is evaluated again, because it may not have to run anymore.
    ///
    /// When `defer_prompts` is true and an interactive prompt would be shown,
    /// returns [`PreparedStep::DeferredForPrompt`] before emitting step events or output
    /// so the caller can drain concurrent steps before prompting.
    pub(super) fn prepare(
        &self,
        opts: &StepExecutionOptions<'_>,
        mut exec_state: StepExecState<'_, '_>,
        snapshot: &WorkflowSnapshot<'_>,
        channels: StepRunChannels<'_>,
        defer_prompts: bool,
        emit_header_before_run: bool,
    ) -> Result<PreparedStep> {
        let StepRunChannels {
            ui,
            step_display,
            event_bus,
        } = channels;

        let checker = exec_state.gap_checker.as_deref_mut();
        let tools_of_required_steps = ToolsOnDemand::new(opts.results, checker);
        let required_steps_block = match (RequiredStepsCheck {
            session: opts.results,
            interpolation: exec_state.context,
            snapshot_store: exec_state.snapshot_store,
            state: exec_state.state,
            interactive: opts.interactive,
            tools: &tools_of_required_steps,
        })
        .check(self.step)
        {
            RequiredStepsVerdict::RunFirst(steps) => return Ok(PreparedStep::RunFirst(steps)),
            RequiredStepsVerdict::Blocked(block) => Some(block),
            RequiredStepsVerdict::Met => None,
        };
        let required_steps_block = required_steps_block.as_ref();

        let step_pad = self.step_pad();
        let step_header = self.step_header_text();
        let needs_force = self.needs_force(opts);

        let mut early = None;
        if defer_prompts && opts.interactive {
            early = self.evaluate_unless_asking(
                opts,
                exec_state.reborrow(),
                snapshot,
                required_steps_block,
            );
            if early.is_none() {
                return Ok(PreparedStep::DeferredForPrompt);
            }
        }

        event_bus.emit(&BivvyEvent::StepPlanned {
            name: self.step_name.to_string(),
            index: self.index,
            total: self.total,
        });

        if emit_header_before_run && self.index > 0 {
            ui.message("");
        }

        let mut evaluated = early.unwrap_or_else(|| {
            self.evaluate(opts, exec_state.reborrow(), snapshot, required_steps_block)
        });
        emit_baseline_events(exec_state.snapshot_store, event_bus);

        let mut dialog = StepDialog {
            header: HeaderPlacement::for_new_block(emit_header_before_run),
            agreed_to: None,
        };
        let mut has_looked_for_tools = false;
        loop {
            let is_for_precondition = evaluated.is_blocked_by_precondition();
            if has_looked_for_tools || !is_for_precondition {
                let channels = StepRunChannels {
                    ui,
                    step_display,
                    event_bus,
                };
                if let Some(action) = self.settle(opts, &evaluated, &mut dialog, channels)? {
                    return Ok(PreparedStep::Finished(Box::new(action)));
                }
            }
            if has_looked_for_tools {
                break;
            }
            has_looked_for_tools = true;

            let checker = exec_state.gap_checker.as_deref_mut();
            let gaps = self.needed_gaps(opts, checker, &evaluated);
            let checker = exec_state.gap_checker.as_deref_mut();
            match self.provide_tools(opts, &gaps, checker, ui, event_bus)? {
                GapsOutcome::Ready { changed: true } => {
                    evaluated =
                        self.evaluate(opts, exec_state.reborrow(), snapshot, required_steps_block);
                    emit_baseline_events(exec_state.snapshot_store, event_bus);
                }
                GapsOutcome::Ready { changed: false } if is_for_precondition => {}
                GapsOutcome::Ready { changed: false } => break,
                GapsOutcome::Unmet(unmet) => {
                    let Some(reason) = block_reason(unmet) else {
                        break;
                    };
                    let action = self.handle_block(
                        &reason,
                        &step_header,
                        &step_pad,
                        event_bus,
                        step_display,
                        dialog.header,
                    );
                    return Ok(PreparedStep::Finished(Box::new(action)));
                }
            }
        }
        let StepExecState {
            context,
            state,
            gap_checker,
            ..
        } = exec_state;

        let mut header_emitted = dialog.header == HeaderPlacement::AlreadyShown;
        if !self.step.output.prompts.is_empty() {
            for prompt_config in &self.step.output.prompts {
                if context.resolve(&prompt_config.key).is_some() {
                    continue;
                }

                if !opts.interactive {
                    if let Some(answer) = default_answer(prompt_config) {
                        context.prompts.insert(prompt_config.key.clone(), answer);
                    } else {
                        return Err(BivvyError::StepExecutionError {
                            step: self.step_name.to_string(),
                            message: format!(
                                "Prompt '{key}' requires a value in non-interactive mode. \
                                 Give the prompt a default, or set {key} under vars. If a \
                                 template asks for it, set {key} under the step's inputs.",
                                key = prompt_config.key
                            ),
                        });
                    }
                    continue;
                }

                if !header_emitted {
                    step_display.message(&step_header);
                    header_emitted = true;
                }
                let ui_prompt = config_prompt_to_ui_prompt(prompt_config);
                let result = ui.prompt(&ui_prompt)?;
                opts.results.files_may_have_changed();
                context
                    .prompts
                    .insert(prompt_config.key.clone(), result.as_string());
            }
        }

        event_bus.emit(&BivvyEvent::StepDecided {
            name: self.step_name.to_string(),
            decision: "run".to_string(),
            reason: evaluated.run_reason.clone(),
            trace: Some(DecisionTrace {
                behavior_flags: make_behavior_flags(self.step, needs_force),
                ..Default::default()
            }),
        });
        event_bus.emit(&BivvyEvent::StepStarting {
            name: self.step_name.to_string(),
        });

        let tools = if opts.dry_run {
            StepTools::new()
        } else {
            opts.results
                .tools_to_start(self.step, gap_checker.as_deref_mut())
        };
        Ok(PreparedStep::ReadyToRun(Box::new(ReadyStep {
            needs_force,
            reason_line: evaluated
                .run_reason
                .as_deref()
                .filter(|_| opts.show_run_reasons)
                .map(|reason| self.reason_line(reason)),
            run_reason: evaluated.run_reason,
            tools,
            start_check: opts.results.start_check(self.step, state, opts.interactive),
        })))
    }

    /// Emit terminal step events and map an execution result into a [`StepAction`].
    pub(super) fn finalize_execution(
        &self,
        exec_result: super::execution::StepExecutionResult,
        event_bus: &mut EventBus,
    ) -> StepAction {
        let duration_ms = exec_result.result.duration.as_millis() as u64;
        match exec_result.result.status() {
            StepStatus::Completed => {
                event_bus.emit(&BivvyEvent::StepCompleted {
                    name: self.step_name.to_string(),
                    success: true,
                    exit_code: exec_result.result.exit_code,
                    duration_ms,
                    error: None,
                });
                event_bus.emit(&BivvyEvent::StepOutcome {
                    name: self.step_name.to_string(),
                    outcome: StepOutcomeKind::Completed,
                    detail: None,
                    duration_ms: Some(duration_ms),
                });
            }
            StepStatus::Failed => {
                event_bus.emit(&BivvyEvent::StepCompleted {
                    name: self.step_name.to_string(),
                    success: false,
                    exit_code: exec_result.result.exit_code,
                    duration_ms,
                    error: exec_result.result.error.clone(),
                });
                event_bus.emit(&BivvyEvent::StepOutcome {
                    name: self.step_name.to_string(),
                    outcome: StepOutcomeKind::Failed,
                    detail: exec_result.result.error.clone(),
                    duration_ms: Some(duration_ms),
                });
            }
            StepStatus::Skipped => {
                let reason = exec_result
                    .result
                    .recovery_detail
                    .clone()
                    .unwrap_or_else(|| "skipped".to_string());
                event_bus.emit(&BivvyEvent::StepSkipped {
                    name: self.step_name.to_string(),
                    reason: reason.clone(),
                });
                event_bus.emit(&BivvyEvent::StepOutcome {
                    name: self.step_name.to_string(),
                    outcome: StepOutcomeKind::Declined,
                    detail: Some(reason),
                    duration_ms: Some(duration_ms),
                });
            }
            StepStatus::Cancelled => {
                let detail = exec_result
                    .result
                    .recovery_detail
                    .clone()
                    .or_else(|| Some("Cancelled".to_string()));
                event_bus.emit(&BivvyEvent::StepOutcome {
                    name: self.step_name.to_string(),
                    outcome: StepOutcomeKind::Cancelled,
                    detail,
                    duration_ms: Some(duration_ms),
                });
            }
            _ => {}
        }

        if exec_result.cancelled {
            return StepAction::Cancelled(exec_result.result);
        }

        if exec_result.aborted {
            return StepAction::Aborted(exec_result.result);
        }

        let status = exec_result.result.status();
        match status {
            StepStatus::Completed => StepAction::Completed(exec_result.result),
            StepStatus::Failed => {
                if exec_result.skipped_by_user {
                    StepAction::Skipped(exec_result.result, SkipCategory::RecoverySkipped)
                } else {
                    StepAction::Failed(exec_result.result)
                }
            }
            StepStatus::Skipped => {
                StepAction::Skipped(exec_result.result, SkipCategory::RecoverySkipped)
            }
            _ => StepAction::Completed(exec_result.result),
        }
    }

    /// Execute the step through the full decision/execution lifecycle.
    ///
    /// This method handles:
    /// - Requirement gap resolution
    /// - Decision engine evaluation
    /// - Prompts (rerun, autorun, confirm, sensitive)
    /// - Step-level template prompts
    /// - Step execution with retry and recovery
    /// - Event emission for all step-level events
    ///
    /// Returns what happened, or the steps that have to run before this one.
    pub fn execute(
        &self,
        opts: &StepExecutionOptions<'_>,
        exec_state: StepExecState<'_, '_>,
        snapshot: &WorkflowSnapshot<'_>,
        channels: StepRunChannels<'_>,
    ) -> Result<StepTurn> {
        let StepExecState {
            context,
            step_overrides,
            gap_checker,
            snapshot_store,
            state,
            satisfaction_cache,
            named_check_results,
        } = exec_state;
        let StepRunChannels {
            ui,
            step_display,
            event_bus,
        } = channels;
        let WorkflowSnapshot {
            steps,
            results,
            failed_steps,
            blocked_steps: _,
            user_skipped_steps,
            satisfied_steps,
        } = *snapshot;

        let prepared = self.prepare(
            opts,
            StepExecState {
                context,
                step_overrides,
                gap_checker,
                snapshot_store,
                state,
                satisfaction_cache,
                named_check_results,
            },
            snapshot,
            StepRunChannels {
                ui,
                step_display,
                event_bus,
            },
            false,
            true,
        )?;

        let ready = match prepared {
            PreparedStep::Finished(action) => return Ok(StepTurn::Done(action)),
            PreparedStep::RunFirst(steps) => return Ok(StepTurn::RunFirst(steps)),
            PreparedStep::DeferredForPrompt => {
                unreachable!("prepare with defer_prompts = false never defers")
            }
            PreparedStep::ReadyToRun(ready) => *ready,
        };

        if let Some(line) = &ready.reason_line {
            step_display.message(line);
        }

        let step_ctx = StepContext {
            name: self.step_name,
            command: &self.step.execution.command,
            requires: &self.step.requires,
            template: None,
        };

        let workflow_state = {
            let step_refs: Vec<(&str, &ResolvedStep)> = steps
                .iter()
                .map(|(name, step)| (name.as_str(), step))
                .collect();
            let mut outcomes = HashMap::new();
            for r in results {
                outcomes.insert(r.name.clone(), r.status());
            }
            for s in satisfied_steps {
                outcomes.entry(s.clone()).or_insert(StepStatus::Completed);
            }
            for s in failed_steps {
                outcomes.entry(s.clone()).or_insert(StepStatus::Failed);
            }
            for s in user_skipped_steps {
                outcomes.entry(s.clone()).or_insert(StepStatus::Skipped);
            }
            (step_refs, outcomes)
        };
        let ws = diagnostic::WorkflowState {
            steps: &workflow_state.0,
            outcomes: &workflow_state.1,
        };

        let step_number = self.step_number();
        let step_indent = self.step_indent();
        let identity = StepIdentity {
            step: self.step,
            name: self.step_name,
            number: &step_number,
            indent: step_indent,
        };
        let process_env = opts.results.process_env();
        let run_env = StepRunEnv {
            project_root: opts.project_root,
            workflow_name: opts.workflow_name,
            log_path: opts.log_path,
            context,
            base_env: opts.base_env,
            process_env: &process_env,
            results: opts.results,
        };
        let exec_overrides =
            super::decision::resolve_step_exec_overrides(step_overrides.get(self.step_name));
        let run_flags = StepRunFlags {
            needs_force: ready.needs_force,
            dry_run: opts.dry_run,
            interactive: opts.interactive,
            diagnostic_funnel: opts.diagnostic_funnel,
            run_lock_override: exec_overrides.run_lock,
            timeout_override: exec_overrides.timeout,
            no_output_timeout_override: exec_overrides.no_output_timeout,
            after_always: opts.after_always,
            secret_patterns: opts.secret_patterns.to_vec(),
            run_slots: opts.run_slots.cloned(),
            slot_weight_override: exec_overrides.slot_weight,
            recorder: (!opts.dry_run)
                .then(|| {
                    opts.results
                        .recorder(self.step, context, ready.tools, ready.start_check)
                })
                .flatten(),
        };
        let run_diagnostics = StepRunDiagnostics {
            step_ctx: &step_ctx,
            workflow_state: &ws,
        };
        let exec_result = execute_step_with_recovery(
            &identity,
            &run_env,
            &run_flags,
            &run_diagnostics,
            StepRunUi {
                ui,
                step_display,
                event_bus,
            },
        );
        let exec_result = match exec_result {
            Ok(mut res) => {
                res.result.run_reason = ready.run_reason;
                res
            }
            Err(BivvyError::RequiredStepsUnmet(StartRefusal::RunFirst(steps))) => {
                return Ok(StepTurn::RunFirst(steps));
            }
            Err(BivvyError::RequiredStepsUnmet(StartRefusal::Blocked(block))) => {
                let shown = HeaderPlacement::AlreadyShown;
                let action = self.handle_refused_start(block, event_bus, step_display, shown);
                return Ok(StepTurn::Done(Box::new(action)));
            }
            Err(e @ BivvyError::RunLocked { .. }) => {
                let action = self.handle_run_locked(e.to_string(), ui, event_bus);
                return Ok(StepTurn::Done(Box::new(action)));
            }
            Err(e @ BivvyError::SlotUnavailable { .. }) => {
                let action = self.handle_slot_unavailable(e.to_string(), ui, event_bus);
                return Ok(StepTurn::Done(Box::new(action)));
            }
            Err(e) => return Err(e),
        };

        let action = self.finalize_execution(exec_result, event_bus);
        Ok(StepTurn::Done(Box::new(action)))
    }

    /// Record a worktree run-lock conflict as a blocked step action.
    pub(super) fn handle_run_locked(
        &self,
        message: String,
        ui: &mut dyn UserInterface,
        event_bus: &mut EventBus,
    ) -> StepAction {
        event_bus.emit(&BivvyEvent::StepDecided {
            name: self.step_name.to_string(),
            decision: "block".to_string(),
            reason: Some("run_locked".to_string()),
            trace: None,
        });
        event_bus.emit(&BivvyEvent::StepOutcome {
            name: self.step_name.to_string(),
            outcome: StepOutcomeKind::Blocked,
            detail: Some(message.clone()),
            duration_ms: None,
        });
        ui.error(&format!("Error: {}", message));
        StepAction::RunLocked { message }
    }

    /// Record a run-slot timeout or pre-run resource limit refusal as a blocked step action.
    pub(super) fn handle_slot_unavailable(
        &self,
        message: String,
        ui: &mut dyn UserInterface,
        event_bus: &mut EventBus,
    ) -> StepAction {
        event_bus.emit(&BivvyEvent::StepDecided {
            name: self.step_name.to_string(),
            decision: "block".to_string(),
            reason: Some("slot_unavailable".to_string()),
            trace: None,
        });
        event_bus.emit(&BivvyEvent::StepOutcome {
            name: self.step_name.to_string(),
            outcome: StepOutcomeKind::Blocked,
            detail: Some(message.clone()),
            duration_ms: None,
        });
        ui.error(&format!("Error: {}", message));
        StepAction::Blocked {
            reason_kind: BlockReasonKind::SlotUnavailable,
            message,
        }
    }

    /// Block a step whose attempt did not start because of a step it needs.
    pub(super) fn handle_refused_start(
        &self,
        block: RequiredStepsBlock,
        event_bus: &mut EventBus,
        step_display: &mut dyn StepDisplay,
        header: HeaderPlacement,
    ) -> StepAction {
        self.handle_block(
            &BlockReason::RequiredStepsNotPassed(block),
            &self.step_header_text(),
            &self.step_pad(),
            event_bus,
            step_display,
            header,
        )
    }

    /// Handle a blocked step (dependency failed, precondition failed, etc.).
    #[allow(clippy::too_many_arguments)]
    fn handle_block(
        &self,
        reason: &BlockReason,
        step_header_text: &str,
        step_pad: &str,
        event_bus: &mut EventBus,
        step_display: &mut dyn StepDisplay,
        header: HeaderPlacement,
    ) -> StepAction {
        let (reason_str, reason_kind) = match reason {
            BlockReason::DependencyFailed { dependency } => {
                event_bus.emit(&BivvyEvent::DependencyBlocked {
                    name: self.step_name.to_string(),
                    blocked_by: dependency.clone(),
                    reason: "dependency_failed".to_string(),
                });
                ("dependency_failed", BlockReasonKind::DependencyFailed)
            }
            BlockReason::DependencySkipped { .. } => {
                ("dependency_skipped", BlockReasonKind::DependencyUnsatisfied)
            }
            BlockReason::PreconditionFailed { .. } => {
                ("precondition_failed", BlockReasonKind::PreconditionFailed)
            }
            BlockReason::DependencyUnsatisfied { .. } => (
                "dependency_unsatisfied",
                BlockReasonKind::DependencyUnsatisfied,
            ),
            BlockReason::RequiredStepsNotPassed(_) => (
                "required_steps_not_passed",
                BlockReasonKind::RequiredStepsNotPassed,
            ),
            BlockReason::RequirementNotMet { .. } => {
                ("requirement_not_met", BlockReasonKind::RequirementNotMet)
            }
        };
        let message = reason.message();
        event_bus.emit(&BivvyEvent::StepDecided {
            name: self.step_name.to_string(),
            decision: "block".to_string(),
            reason: Some(reason_str.to_string()),
            trace: None,
        });
        let status_line = format!(
            "{}{}",
            step_pad,
            StatusKind::Blocked.format(self.theme, &message)
        );
        header.show_with(step_header_text, &status_line, step_display);

        event_bus.emit(&BivvyEvent::StepOutcome {
            name: self.step_name.to_string(),
            outcome: StepOutcomeKind::Blocked,
            detail: Some(message.clone()),
            duration_ms: None,
        });

        if matches!(reason, BlockReason::DependencySkipped { .. }) {
            StepAction::Skipped(
                StepResult::skipped(&self.step.name, CheckResult::passed("Dependency skipped")),
                SkipCategory::DependencySkipped,
            )
        } else {
            StepAction::Blocked {
                reason_kind,
                message,
            }
        }
    }

    /// Handle an auto-satisfied step (check passed, no prompt needed).
    #[allow(clippy::too_many_arguments)]
    fn handle_auto_satisfied(
        &self,
        eval_result: &EvaluationResult,
        step_header_text: &str,
        step_pad: &str,
        needs_force: bool,
        event_bus: &mut EventBus,
        step_display: &mut dyn StepDisplay,
        header: HeaderPlacement,
    ) -> Result<StepAction> {
        event_bus.emit(&BivvyEvent::StepDecided {
            name: self.step_name.to_string(),
            decision: "skip".to_string(),
            reason: Some("auto_satisfied".to_string()),
            trace: Some(DecisionTrace {
                behavior_flags: make_behavior_flags(self.step, needs_force),
                ..Default::default()
            }),
        });
        event_bus.emit(&BivvyEvent::StepSkipped {
            name: self.step_name.to_string(),
            reason: eval_result.reason.clone(),
        });
        event_bus.emit(&BivvyEvent::StepOutcome {
            name: self.step_name.to_string(),
            outcome: StepOutcomeKind::Satisfied,
            detail: Some(eval_result.reason.clone()),
            duration_ms: None,
        });
        let skip_label = crate::ui::satisfaction_label(&eval_result.reason);
        let status_line = format!(
            "{}{}",
            step_pad,
            StatusKind::Success.format(self.theme, &skip_label)
        );
        header.show_with(step_header_text, &status_line, step_display);
        Ok(self.satisfied_action(eval_result))
    }

    fn satisfied_action(&self, eval_result: &EvaluationResult) -> StepAction {
        let result = StepResult::check_passed(
            &self.step.name,
            CheckResult::passed(eval_result.reason.clone()),
        );
        let result = match &eval_result.satisfaction {
            Some(satisfaction) => result.with_satisfied_by(satisfaction.basis.into()),
            None => result,
        };
        StepAction::Skipped(result, SkipCategory::Satisfied)
    }

    /// Handle a prompt decision. Returns `Some(StepAction)` if the step should
    /// not proceed to execution (user declined), or `None` to fall through.
    fn handle_prompt(
        &self,
        prompt_key: &str,
        eval_result: &EvaluationResult,
        step_pad: &str,
        event_bus: &mut EventBus,
        ui: &mut dyn UserInterface,
        step_display: &mut dyn StepDisplay,
    ) -> Result<Option<StepAction>> {
        if prompt_key.starts_with("rerun_") {
            let prompt_text = format!("{}. Run again?", eval_result.reason);
            let prompt = Prompt {
                key: prompt_key.to_string(),
                question: format!("{}{}", step_pad, prompt_text),
                prompt_type: PromptType::Select {
                    options: vec![
                        PromptOption {
                            label: "No  (n)".to_string(),
                            value: "no".to_string(),
                        },
                        PromptOption {
                            label: "Yes (y)".to_string(),
                            value: "yes".to_string(),
                        },
                    ],
                },
                default: Some("no".to_string()),
            };
            let answer = ui.prompt(&prompt)?;
            if !answer.yes_or_no(prompt_key)? {
                event_bus.emit(&BivvyEvent::StepSkipped {
                    name: self.step_name.to_string(),
                    reason: eval_result.reason.clone(),
                });
                event_bus.emit(&BivvyEvent::StepOutcome {
                    name: self.step_name.to_string(),
                    outcome: StepOutcomeKind::Satisfied,
                    detail: Some(eval_result.reason.clone()),
                    duration_ms: None,
                });
                let skip_label = crate::ui::satisfaction_label(&eval_result.reason);
                step_display.message(&format!(
                    "{}{}",
                    step_pad,
                    StatusKind::Success.format(self.theme, &skip_label)
                ));
                return Ok(Some(self.satisfied_action(eval_result)));
            }
        } else if prompt_key.starts_with("autorun_") {
            let prompt_text = format!("Run {}?", self.step.title);
            let prompt = Prompt {
                key: prompt_key.to_string(),
                question: format!("{}{}", step_pad, prompt_text),
                prompt_type: PromptType::Select {
                    options: vec![
                        PromptOption {
                            label: "Yes (y)".to_string(),
                            value: "yes".to_string(),
                        },
                        PromptOption {
                            label: "No  (n)".to_string(),
                            value: "no".to_string(),
                        },
                    ],
                },
                default: Some("yes".to_string()),
            };
            event_bus.emit(&BivvyEvent::UserPrompted {
                step: Some(self.step_name.to_string()),
                prompt: prompt_text,
                options: vec!["Yes (y)".to_string(), "No  (n)".to_string()],
            });
            let answer = ui.prompt(&prompt)?;
            let is_yes = answer.yes_or_no(prompt_key)?;
            event_bus.emit(&BivvyEvent::UserResponded {
                step: Some(self.step_name.to_string()),
                input: if is_yes { "yes" } else { "no" }.to_string(),
                method: crate::logging::InputMethod::ArrowSelect,
            });
            if !is_yes {
                event_bus.emit(&BivvyEvent::StepDecided {
                    name: self.step_name.to_string(),
                    decision: "skip".to_string(),
                    reason: Some("user_declined_auto_run".to_string()),
                    trace: None,
                });
                event_bus.emit(&BivvyEvent::StepSkipped {
                    name: self.step_name.to_string(),
                    reason: "user_declined_auto_run".to_string(),
                });
                event_bus.emit(&BivvyEvent::StepOutcome {
                    name: self.step_name.to_string(),
                    outcome: StepOutcomeKind::Declined,
                    detail: Some("user_declined_auto_run".to_string()),
                    duration_ms: None,
                });
                step_display.message(&format!(
                    "{}{}",
                    step_pad,
                    self.theme.format_skipped("Skipped")
                ));
                return Ok(Some(StepAction::Skipped(
                    StepResult::skipped(
                        &self.step.name,
                        CheckResult::passed("User declined to run"),
                    ),
                    SkipCategory::UserDeclined,
                )));
            }
        } else if prompt_key.starts_with("confirm_") {
            let prompt_text = format!("{}?", self.step.title);
            let prompt = Prompt {
                key: prompt_key.to_string(),
                question: format!("{}{}", step_pad, prompt_text),
                prompt_type: PromptType::Select {
                    options: vec![
                        PromptOption {
                            label: "Yes (y)".to_string(),
                            value: "yes".to_string(),
                        },
                        PromptOption {
                            label: "No  (n)".to_string(),
                            value: "no".to_string(),
                        },
                    ],
                },
                default: Some("yes".to_string()),
            };
            event_bus.emit(&BivvyEvent::UserPrompted {
                step: Some(self.step_name.to_string()),
                prompt: prompt_text,
                options: vec!["Yes (y)".to_string(), "No  (n)".to_string()],
            });
            let answer = ui.prompt(&prompt)?;
            let is_yes = answer.yes_or_no(prompt_key)?;
            event_bus.emit(&BivvyEvent::UserResponded {
                step: Some(self.step_name.to_string()),
                input: if is_yes { "yes" } else { "no" }.to_string(),
                method: crate::logging::InputMethod::ArrowSelect,
            });
            if !is_yes {
                event_bus.emit(&BivvyEvent::StepDecided {
                    name: self.step_name.to_string(),
                    decision: "skip".to_string(),
                    reason: Some("user_declined".to_string()),
                    trace: None,
                });
                event_bus.emit(&BivvyEvent::StepSkipped {
                    name: self.step_name.to_string(),
                    reason: "user_declined".to_string(),
                });
                event_bus.emit(&BivvyEvent::StepOutcome {
                    name: self.step_name.to_string(),
                    outcome: StepOutcomeKind::Declined,
                    detail: Some("user_declined".to_string()),
                    duration_ms: None,
                });
                step_display.message(&format!(
                    "{}{}",
                    step_pad,
                    self.theme.format_skipped("Skipped")
                ));
                return Ok(Some(StepAction::Skipped(
                    StepResult::skipped(&self.step.name, CheckResult::passed("User declined")),
                    SkipCategory::UserDeclined,
                )));
            }
        } else if prompt_key.starts_with("sensitive_") {
            let prompt_text = "Handles sensitive data. Continue?";
            let prompt = Prompt {
                key: prompt_key.to_string(),
                question: prompt_text.to_string(),
                prompt_type: PromptType::Select {
                    options: vec![
                        PromptOption {
                            label: "Yes (y)".to_string(),
                            value: "yes".to_string(),
                        },
                        PromptOption {
                            label: "No (n)".to_string(),
                            value: "no".to_string(),
                        },
                    ],
                },
                default: Some("yes".to_string()),
            };
            event_bus.emit(&BivvyEvent::UserPrompted {
                step: Some(self.step_name.to_string()),
                prompt: prompt_text.to_string(),
                options: vec!["Yes (y)".to_string(), "No (n)".to_string()],
            });
            let answer = ui.prompt(&prompt)?;
            let is_yes = answer.yes_or_no(prompt_key)?;
            event_bus.emit(&BivvyEvent::UserResponded {
                step: Some(self.step_name.to_string()),
                input: if is_yes { "yes" } else { "no" }.to_string(),
                method: crate::logging::InputMethod::ArrowSelect,
            });
            if !is_yes {
                if self.step.behavior.skippable {
                    event_bus.emit(&BivvyEvent::StepSkipped {
                        name: self.step_name.to_string(),
                        reason: "user_declined_sensitive".to_string(),
                    });
                    event_bus.emit(&BivvyEvent::StepOutcome {
                        name: self.step_name.to_string(),
                        outcome: StepOutcomeKind::Declined,
                        detail: Some("user_declined_sensitive".to_string()),
                        duration_ms: None,
                    });
                    step_display.message(&format!(
                        "{}{}",
                        step_pad,
                        self.theme
                            .format_skipped("Skipped (declined sensitive step)")
                    ));
                    return Ok(Some(StepAction::Skipped(
                        StepResult::skipped(
                            &self.step.name,
                            CheckResult::passed("User declined sensitive step"),
                        ),
                        SkipCategory::UserDeclined,
                    )));
                } else {
                    return Err(BivvyError::StepExecutionError {
                        step: self.step_name.to_string(),
                        message: format!(
                            "Step '{}' is sensitive and not skippable, but user declined",
                            self.step.title
                        ),
                    });
                }
            }
        }

        Ok(None)
    }
}

/// Map a [`SkipReason`] (produced by the decision engine) to the typed
/// terminal [`StepOutcomeKind`] it represents.
///
/// `SkipReason::AutoSatisfied` is handled by `handle_auto_satisfied` and
/// never reaches the generic skip fall-through, but we map it here for
/// completeness so a future caller cannot misroute it.
fn skip_reason_to_outcome(reason: &SkipReason) -> StepOutcomeKind {
    match reason {
        SkipReason::CheckPassed | SkipReason::Satisfied | SkipReason::AutoSatisfied => {
            StepOutcomeKind::Satisfied
        }
        SkipReason::UserDeclined | SkipReason::SensitiveDeclined | SkipReason::PromptPolicy => {
            StepOutcomeKind::Declined
        }
    }
}

/// Drain pending baseline events from the snapshot store and emit them on the event bus.
fn emit_baseline_events(snapshot_store: &mut SnapshotStore, event_bus: &mut EventBus) {
    for evt in snapshot_store.drain_events() {
        match evt.change {
            crate::snapshots::BaselineChange::Established => {
                event_bus.emit(&BivvyEvent::BaselineEstablished {
                    step: evt.step,
                    target: evt.target,
                    hash: evt.hash,
                    scope: evt.scope,
                });
            }
            crate::snapshots::BaselineChange::Updated { old_hash } => {
                event_bus.emit(&BivvyEvent::BaselineUpdated {
                    step: evt.step,
                    target: evt.target,
                    old_hash,
                    new_hash: evt.hash,
                });
            }
            crate::snapshots::BaselineChange::Unchanged => {}
        }
    }
}

/// Build behavior flags from a resolved step and force status.
fn make_behavior_flags(step: &ResolvedStep, forced: bool) -> BehaviorFlags {
    BehaviorFlags {
        skippable: step.behavior.skippable,
        required: step.behavior.required,
        forced,
        auto_run: step.behavior.auto_run,
        prompt_on_rerun: step.behavior.prompt_on_rerun,
        confirm: step.behavior.confirm,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steps::{
        ResolvedBehavior, ResolvedEnvironmentVars, ResolvedExecution, ResolvedHooks,
        ResolvedOutput, ResolvedScoping,
    };

    fn dummy_step(name: &str) -> ResolvedStep {
        ResolvedStep {
            name: name.to_string(),
            title: name.to_string(),
            description: None,
            depends_on: vec![],
            requires: vec![],
            inputs: HashMap::new(),
            satisfied_when: vec![],
            execution: ResolvedExecution::default(),
            env_vars: ResolvedEnvironmentVars::default(),
            behavior: ResolvedBehavior::default(),
            hooks: ResolvedHooks::default(),
            output: ResolvedOutput::default(),
            scoping: ResolvedScoping::default(),
        }
    }

    /// `step_indent` must match the rendered step number width plus a single
    /// space — so error blocks, status lines, and recovery prompts align under
    /// the step name.
    #[test]
    fn step_indent_matches_step_number_width() {
        let step = dummy_step("setup");
        let theme = BivvyTheme::new();
        let mgr = StepManager::new(&step, "setup", 0, 3, &theme);
        assert_eq!(mgr.step_number(), "[1/3]");
        assert_eq!(mgr.step_indent(), 6);
        assert_eq!(mgr.step_pad(), "      ");
        let mgr = StepManager::new(&step, "setup", 9, 15, &theme);
        assert_eq!(mgr.step_number(), "[10/15]");
        assert_eq!(mgr.step_indent(), 8);
        assert_eq!(mgr.step_pad(), "        ");
        let mgr = StepManager::new(&step, "setup", 0, 1, &theme);
        assert_eq!(mgr.step_number(), "[1/1]");
        assert_eq!(mgr.step_indent(), 6);
        let mgr = StepManager::new(&step, "setup", 99, 100, &theme);
        assert_eq!(mgr.step_number(), "[100/100]");
        assert_eq!(mgr.step_indent(), 10);
    }
}
