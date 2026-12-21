//! Step-level execution manager.
//!
//! Owns step state and handles step execution, prompts, error blocks,
//! and step-level UI output. Extracted from `orchestrate.rs` to separate
//! step-level concerns from workflow-level orchestration.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::CheckResult;
use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::error::{BivvyError, Result};
use crate::logging::{BehaviorFlags, BivvyEvent, DecisionTrace, EventBus, StepOutcomeKind};
use crate::requirements::checker::GapChecker;
use crate::requirements::installer;
use crate::snapshots::SnapshotStore;
use crate::state::satisfaction::SatisfactionCache;
use crate::state::StateStore;
use crate::steps::{ResolvedStep, StepResult, StepStatus};
use crate::ui::theme::BivvyTheme;
use crate::ui::{Prompt, PromptOption, PromptType, StatusKind, UserInterface};

use super::decision::{BlockReason, SkipReason, StepDecision};
use super::diagnostic;
use super::display::StepDisplay;
use super::engine::{self, EngineContext, EvaluationResult};
use super::execution::{
    config_prompt_to_ui_prompt, execute_step_with_recovery, StepIdentity, StepRunDiagnostics,
    StepRunEnv, StepRunFlags, StepRunUi,
};
use super::json_report::BlockReasonKind;
use super::patterns::StepContext;
use super::run_slots::RunSlotsPolicy;
use super::satisfaction;
use super::tree_cache::{RequiredStepsGateOutcome, TreeSatisfactionOutcome};

/// Options passed from the workflow layer to control step execution.
pub(super) struct StepExecutionOptions<'a> {
    pub dry_run: bool,
    pub interactive: bool,
    pub diagnostic_funnel: bool,
    pub project_root: &'a Path,
    pub workflow_name: Option<&'a str>,
    pub log_path: Option<&'a Path>,
    /// YAML-defined env (settings + workflow), pre-merged in priority order.
    /// Step-level env layers and `process_env` are applied on top.
    pub base_env: &'a HashMap<String, String>,
    /// Parent process environment. Wins over `base_env` and step env.
    pub process_env: &'a HashMap<String, String>,
    pub force_steps: &'a HashSet<String>,
    pub force_all: bool,
    pub provided_requirements: &'a HashSet<String>,
    pub after_always: bool,
    pub secret_patterns: &'a [String],
    pub run_slots: Option<&'a RunSlotsPolicy>,
    pub tree_outcome: Option<&'a TreeSatisfactionOutcome>,
    pub required_steps_gate: Option<&'a RequiredStepsGateOutcome>,
    pub capture_tree_baseline_branch: Option<&'a str>,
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
    /// A required tool or environment requirement was not met.
    RequirementNotMet,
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

/// Outcome of the pre-execution evaluation phase for a step.
pub(super) enum PreparedStep {
    /// Step requires an interactive prompt and was deferred while concurrent steps are running.
    DeferredForPrompt,
    /// Step completed without executing a command (blocked, auto-satisfied, or skipped).
    Finished(Box<StepAction>),
    /// Step is ready to run its command.
    ReadyToRun { needs_force: bool },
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

    /// Run pre-execution checks, decision engine evaluation, and prompts.
    ///
    /// When `defer_prompts` is true and an interactive prompt would be shown,
    /// returns [`PreparedStep::DeferredForPrompt`] before emitting step events or output
    /// so the caller can drain concurrent steps before prompting.
    pub(super) fn prepare(
        &self,
        opts: &StepExecutionOptions<'_>,
        exec_state: StepExecState<'_, '_>,
        snapshot: &WorkflowSnapshot<'_>,
        channels: StepRunChannels<'_>,
        defer_prompts: bool,
        emit_header_before_run: bool,
    ) -> Result<PreparedStep> {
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
            failed_steps,
            blocked_steps,
            user_skipped_steps,
            satisfied_steps,
            ..
        } = *snapshot;

        let step_pad = self.step_pad();
        let step_header = self.step_header_text();

        let mut prechecked_gaps = None;
        if defer_prompts && opts.interactive {
            if let Some(ref mut checker) = gap_checker {
                let provided = if opts.provided_requirements.is_empty() {
                    None
                } else {
                    Some(opts.provided_requirements)
                };
                let gaps = checker.check_step(self.step, provided);
                if !gaps.is_empty() {
                    return Ok(PreparedStep::DeferredForPrompt);
                }
                prechecked_gaps = Some(gaps);
            }
        }

        let needs_force = opts.should_force(self.step_name) || self.step.behavior.force;

        if !opts.dry_run {
            if let Some(check) = self.step.execution.effective_check() {
                if check.has_named_checks() {
                    let mut evaluator =
                        CheckEvaluator::new(opts.project_root, context, snapshot_store)
                            .with_step(self.step_name);
                    if let Some(wf) = opts.workflow_name {
                        evaluator = evaluator.with_workflow(wf);
                    }
                    let step_named = satisfaction::collect_named_check_results(
                        self.step_name,
                        &check,
                        &mut evaluator,
                    );
                    named_check_results.extend(step_named);
                }
            }
        }

        let mut pre_evaluated: Option<EvaluationResult> = None;
        if defer_prompts && opts.interactive {
            let empty_gaps = HashSet::new();
            let mut scratch_cache = SatisfactionCache::empty(std::path::PathBuf::new());
            let preview_eval = if opts.dry_run {
                EvaluationResult {
                    decision: StepDecision::AutoRun,
                    reason: "dry run".to_string(),
                    satisfaction: None,
                }
            } else {
                let mut engine_ctx = EngineContext {
                    steps,
                    project_root: opts.project_root,
                    interpolation: context,
                    snapshot_store,
                    state,
                    step_overrides,
                    force: opts.force_steps,
                    force_all: opts.force_all,
                    named_check_results,
                    satisfaction_cache: &mut scratch_cache,
                    evaluated: HashMap::new(),
                    failed_steps,
                    blocked_steps,
                    user_skipped_steps,
                    satisfied_steps,
                    workflow_name: opts.workflow_name,
                    unresolved_gaps: &empty_gaps,
                    tree_outcome: opts.tree_outcome,
                    required_steps_gate: opts.required_steps_gate,
                };
                engine::evaluate_step(self.step_name, &mut engine_ctx)
            };
            let has_unresolved_step_prompt = self
                .step
                .output
                .prompts
                .iter()
                .any(|p| context.resolve(&p.key).is_none());
            let would_prompt = matches!(preview_eval.decision, StepDecision::Prompt { .. })
                || (matches!(
                    preview_eval.decision,
                    StepDecision::AutoRun | StepDecision::Run
                ) && has_unresolved_step_prompt);
            if would_prompt {
                return Ok(PreparedStep::DeferredForPrompt);
            }
            if let Some(ref computed) = preview_eval.satisfaction {
                if computed.satisfied {
                    satisfaction_cache.store(
                        self.step_name,
                        crate::state::satisfaction::SatisfactionRecord {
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
            pre_evaluated = Some(preview_eval);
        }

        event_bus.emit(&BivvyEvent::StepPlanned {
            name: self.step_name.to_string(),
            index: self.index,
            total: self.total,
        });

        if emit_header_before_run && self.index > 0 {
            ui.message("");
        }

        let mut unresolved_gaps: HashSet<String> = HashSet::new();
        if let Some(ref mut checker) = gap_checker {
            let gaps = match prechecked_gaps {
                Some(g) => g,
                None => {
                    let provided = if opts.provided_requirements.is_empty() {
                        None
                    } else {
                        Some(opts.provided_requirements)
                    };
                    checker.check_step(self.step, provided)
                }
            };
            if !gaps.is_empty() {
                let installer_ctx = installer::default_context();
                let resolved =
                    installer::handle_gaps(&gaps, checker, ui, opts.interactive, &installer_ctx);
                match resolved {
                    Ok(true) => {}
                    Ok(false) | Err(_) => {
                        for gap in &gaps {
                            event_bus.emit(&BivvyEvent::RequirementGap {
                                name: self.step_name.to_string(),
                                requirement: gap.requirement.clone(),
                                status: format!("{:?}", gap.status),
                            });
                        }
                        unresolved_gaps.insert(self.step_name.to_string());
                    }
                }
            }
        }

        let eval_result = if let Some(cached_eval) = pre_evaluated {
            cached_eval
        } else if opts.dry_run {
            EvaluationResult {
                decision: StepDecision::AutoRun,
                reason: "dry run".to_string(),
                satisfaction: None,
            }
        } else {
            let mut engine_ctx = EngineContext {
                steps,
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
                failed_steps,
                blocked_steps,
                user_skipped_steps,
                satisfied_steps,
                workflow_name: opts.workflow_name,
                unresolved_gaps: &unresolved_gaps,
                tree_outcome: opts.tree_outcome,
                required_steps_gate: opts.required_steps_gate,
            };
            engine::evaluate_step(self.step_name, &mut engine_ctx)
        };

        emit_baseline_events(snapshot_store, event_bus);

        match &eval_result.decision {
            StepDecision::Block { reason } => {
                let action = self.handle_block(
                    reason,
                    &step_header,
                    &step_pad,
                    failed_steps,
                    event_bus,
                    step_display,
                    !emit_header_before_run,
                )?;
                return Ok(PreparedStep::Finished(Box::new(action)));
            }

            StepDecision::Skip {
                reason: SkipReason::AutoSatisfied,
            } => {
                let action = self.handle_auto_satisfied(
                    &eval_result,
                    &step_header,
                    &step_pad,
                    needs_force,
                    event_bus,
                    step_display,
                    !emit_header_before_run,
                )?;
                return Ok(PreparedStep::Finished(Box::new(action)));
            }

            StepDecision::Prompt { prompt_key } => {
                if !opts.interactive && prompt_key.starts_with("rerun_") {
                    let action = self.handle_auto_satisfied(
                        &eval_result,
                        &step_header,
                        &step_pad,
                        needs_force,
                        event_bus,
                        step_display,
                        !emit_header_before_run,
                    )?;
                    return Ok(PreparedStep::Finished(Box::new(action)));
                }

                if emit_header_before_run || opts.interactive {
                    step_display.message(&step_header);
                }

                if opts.interactive {
                    let outcome = self.handle_prompt(
                        prompt_key,
                        &eval_result,
                        &step_pad,
                        event_bus,
                        ui,
                        step_display,
                    )?;
                    if let Some(outcome) = outcome {
                        return Ok(PreparedStep::Finished(Box::new(outcome)));
                    }
                }
            }

            StepDecision::AutoRun | StepDecision::Run => {
                if emit_header_before_run {
                    step_display.message(&step_header);
                }
            }

            StepDecision::Skip { reason } => {
                let status_line = format!(
                    "{}{}",
                    step_pad,
                    StatusKind::Skipped.format(self.theme, reason.message())
                );
                if emit_header_before_run {
                    step_display.message(&step_header);
                    step_display.message(&status_line);
                } else {
                    step_display.message(&format!("{}\n{}", step_header, status_line));
                }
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
                    SkipReason::RequirementNotMet => SkipCategory::RequirementNotMet,
                    _ => SkipCategory::Other,
                };
                return Ok(PreparedStep::Finished(Box::new(StepAction::Skipped(
                    StepResult::skipped(&self.step.name, CheckResult::passed(reason.message())),
                    category,
                ))));
            }
        }

        let mut header_emitted = emit_header_before_run
            || (matches!(eval_result.decision, StepDecision::Prompt { .. }) && opts.interactive);
        if !self.step.output.prompts.is_empty() {
            for prompt_config in &self.step.output.prompts {
                if context.resolve(&prompt_config.key).is_some() {
                    continue;
                }

                if !opts.interactive {
                    if let Some(default) = &prompt_config.default {
                        let default_str = match default {
                            serde_yaml::Value::String(s) => s.clone(),
                            serde_yaml::Value::Bool(b) => b.to_string(),
                            serde_yaml::Value::Number(n) => n.to_string(),
                            _ => format!("{:?}", default),
                        };
                        context
                            .prompts
                            .insert(prompt_config.key.clone(), default_str);
                    } else {
                        return Err(BivvyError::StepExecutionError {
                            step: self.step_name.to_string(),
                            message: format!(
                                "Prompt '{}' requires a value in non-interactive mode. \
                                 Set via env var, template input, or provide a default.",
                                prompt_config.key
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
                context
                    .prompts
                    .insert(prompt_config.key.clone(), result.as_string());
            }
        }

        event_bus.emit(&BivvyEvent::StepDecided {
            name: self.step_name.to_string(),
            decision: "run".to_string(),
            reason: None,
            trace: Some(DecisionTrace {
                behavior_flags: make_behavior_flags(self.step, needs_force),
                ..Default::default()
            }),
        });
        event_bus.emit(&BivvyEvent::StepStarting {
            name: self.step_name.to_string(),
        });

        Ok(PreparedStep::ReadyToRun { needs_force })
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
    /// Returns a `StepAction` describing what happened.
    pub fn execute(
        &self,
        opts: &StepExecutionOptions<'_>,
        exec_state: StepExecState<'_, '_>,
        snapshot: &WorkflowSnapshot<'_>,
        channels: StepRunChannels<'_>,
    ) -> Result<StepAction> {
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

        let needs_force = match prepared {
            PreparedStep::Finished(action) => return Ok(*action),
            PreparedStep::DeferredForPrompt => {
                unreachable!("prepare with defer_prompts = false never defers")
            }
            PreparedStep::ReadyToRun { needs_force } => needs_force,
        };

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
        let run_env = StepRunEnv {
            project_root: opts.project_root,
            workflow_name: opts.workflow_name,
            log_path: opts.log_path,
            context,
            base_env: opts.base_env,
            process_env: opts.process_env,
        };
        let exec_overrides =
            super::decision::resolve_step_exec_overrides(step_overrides.get(self.step_name));
        let run_flags = StepRunFlags {
            needs_force,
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
            capture_tree_baseline_branch: opts.capture_tree_baseline_branch.map(str::to_string),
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
            Ok(res) => res,
            Err(e @ BivvyError::RunLocked { .. }) => {
                return Ok(self.handle_run_locked(e.to_string(), ui, event_bus));
            }
            Err(e @ BivvyError::SlotUnavailable { .. }) => {
                return Ok(self.handle_slot_unavailable(e.to_string(), ui, event_bus));
            }
            Err(e) => return Err(e),
        };

        Ok(self.finalize_execution(exec_result, event_bus))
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

    /// Handle a blocked step (dependency failed, precondition failed, etc.).
    #[allow(clippy::too_many_arguments)]
    fn handle_block(
        &self,
        reason: &BlockReason,
        step_header_text: &str,
        step_pad: &str,
        _failed_steps: &HashSet<String>,
        event_bus: &mut EventBus,
        step_display: &mut dyn StepDisplay,
        atomic_block: bool,
    ) -> Result<StepAction> {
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
            BlockReason::RequiredStepsNotPassed { .. } => (
                "required_steps_not_passed",
                BlockReasonKind::RequiredStepsNotPassed,
            ),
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
        if atomic_block {
            step_display.message(&format!("{}\n{}", step_header_text, status_line));
        } else {
            step_display.message(step_header_text);
            step_display.message(&status_line);
        }

        event_bus.emit(&BivvyEvent::StepOutcome {
            name: self.step_name.to_string(),
            outcome: StepOutcomeKind::Blocked,
            detail: Some(message.clone()),
            duration_ms: None,
        });

        if matches!(reason, BlockReason::DependencySkipped { .. }) {
            Ok(StepAction::Skipped(
                StepResult::skipped(&self.step.name, CheckResult::passed("Dependency skipped")),
                SkipCategory::DependencySkipped,
            ))
        } else {
            Ok(StepAction::Blocked {
                reason_kind,
                message,
            })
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
        atomic_block: bool,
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
        if atomic_block {
            step_display.message(&format!("{}\n{}", step_header_text, status_line));
        } else {
            step_display.message(step_header_text);
            step_display.message(&status_line);
        }
        let from_history = eval_result.satisfaction.as_ref().is_some_and(|s| {
            s.source == crate::state::satisfaction::SatisfactionSource::ExecutionHistory
        });
        Ok(StepAction::Skipped(
            StepResult::check_passed(
                &self.step.name,
                CheckResult::passed(eval_result.reason.clone()),
            )
            .with_satisfied_from_history(from_history),
            SkipCategory::Satisfied,
        ))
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
            if answer.as_string() != "yes" {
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
                let from_history = eval_result.satisfaction.as_ref().is_some_and(|s| {
                    s.source == crate::state::satisfaction::SatisfactionSource::ExecutionHistory
                });
                return Ok(Some(StepAction::Skipped(
                    StepResult::check_passed(
                        &self.step.name,
                        CheckResult::passed(eval_result.reason.clone()),
                    )
                    .with_satisfied_from_history(from_history),
                    SkipCategory::Satisfied,
                )));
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
            let answer_str = answer.as_string();
            event_bus.emit(&BivvyEvent::UserResponded {
                step: Some(self.step_name.to_string()),
                input: answer_str.clone(),
                method: crate::logging::InputMethod::ArrowSelect,
            });
            if answer_str != "yes" {
                // clear_lines removed — surface tracks regions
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
            // clear_lines removed — surface tracks regions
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
            let answer_str = answer.as_string();
            event_bus.emit(&BivvyEvent::UserResponded {
                step: Some(self.step_name.to_string()),
                input: answer_str.clone(),
                method: crate::logging::InputMethod::ArrowSelect,
            });
            if answer_str != "yes" {
                // clear_lines removed — surface tracks regions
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
            // clear_lines removed — surface tracks regions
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
            let answer_str = answer.as_string();
            event_bus.emit(&BivvyEvent::UserResponded {
                step: Some(self.step_name.to_string()),
                input: answer_str.clone(),
                method: crate::logging::InputMethod::ArrowSelect,
            });
            if answer_str != "yes" {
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
            // User chose yes — fall through to execution
        }

        Ok(None) // Fall through to execution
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
        SkipReason::UserDeclined | SkipReason::SensitiveDeclined => StepOutcomeKind::Declined,
        SkipReason::RequirementNotMet => StepOutcomeKind::Blocked,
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

        // [1/3] = 5 chars + space = 6
        let mgr = StepManager::new(&step, "setup", 0, 3, &theme);
        assert_eq!(mgr.step_number(), "[1/3]");
        assert_eq!(mgr.step_indent(), 6);
        assert_eq!(mgr.step_pad(), "      ");

        // [10/15] = 7 chars + space = 8
        let mgr = StepManager::new(&step, "setup", 9, 15, &theme);
        assert_eq!(mgr.step_number(), "[10/15]");
        assert_eq!(mgr.step_indent(), 8);
        assert_eq!(mgr.step_pad(), "        ");

        // [1/1] = 5 chars + space = 6
        let mgr = StepManager::new(&step, "setup", 0, 1, &theme);
        assert_eq!(mgr.step_number(), "[1/1]");
        assert_eq!(mgr.step_indent(), 6);

        // [100/100] = 9 chars + space = 10
        let mgr = StepManager::new(&step, "setup", 99, 100, &theme);
        assert_eq!(mgr.step_number(), "[100/100]");
        assert_eq!(mgr.step_indent(), 10);
    }
}
