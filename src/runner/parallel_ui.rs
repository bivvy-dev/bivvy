//! Parallel execution engine for `WorkflowRunner::run_with_ui`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use tracing::warn;

use crate::checks::CheckResult;
use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::config::ResolvedWorkflow;
use crate::error::{BivvyError, Result};
use crate::logging::{BivvyEvent, EventBus};
use crate::snapshots::SnapshotStore;
use crate::state::satisfaction::{SatisfactionCache, SatisfactionRecord};
use crate::state::{ProjectId, StateStore, TreeResultStore};
use crate::steps::{execute_step, ExecutionOptions, ResolvedStep, StepResult, StepStatus};
use crate::ui::theme::BivvyTheme;
use crate::ui::{OutputMode, UserInterface};

use super::decision::{
    effective_after_always, effective_recorded_result_reuse, effective_requires_passed,
    resolve_step_exec_overrides,
};
use super::diagnostic;
use super::display::{StepDisplay, WorkflowDisplay};
use super::execution::{
    analyze_step_failure, handle_recovery_menu, report_after_hook_errors, FailureAnalysis,
    FailureContext, RecoveryEnv, RecoveryOutcome, RecoveryStep, StepExecutionResult, StepRunUi,
    MAX_STEP_ATTEMPTS,
};
use super::json_report::{build_json_secret_masker, BlockReasonKind, StepRunReport};
use super::orchestrate::{
    build_blocked_report, build_cancelled_report, build_completed_report, build_failed_report,
    build_skipped_report, record_remaining_pending,
};
use super::parallel::step_requires_exclusive_guard;
use super::patterns::StepContext;
use super::plan::ExecutionPlan;
use super::run_slots::{RunSlotsPolicy, SlotWaitEvent, WaitStatusCallback};
use super::scheduler::ParallelScheduler;
use super::step_manager::{
    PreparedStep, SkipCategory, StepAction, StepExecState, StepExecutionOptions, StepManager,
    StepRunChannels, WorkflowSnapshot,
};
use super::tree_cache::{
    evaluate_required_steps_gate, evaluate_step_tree_outcome, record_step_tree_outcome,
    PreparedTreeStep, RequiredStepsEvalContext, TreeRunSession,
};
use super::workflow::{
    record_and_persist_step_result, run_event_workflow_name, run_lock_workflow_name, RunChannels,
    RunContext, RunInputs, WorkflowResult, WorkflowRunner,
};

/// Bundled immutable arguments for [`WorkflowRunner::run_with_ui_parallel`].
pub(super) struct ParallelUiRun<'a> {
    pub ctx: &'a RunContext<'a>,
    pub workflow_name: Option<&'a str>,
    pub resolved_workflow: &'a ResolvedWorkflow,
    pub plan: ExecutionPlan,
    pub ordered_names: Vec<String>,
    pub reports_by_name: HashMap<String, StepRunReport>,
    pub step_base_envs: &'a HashMap<String, HashMap<String, String>>,
    pub workflow_non_interactive: bool,
    pub effective_overrides: &'a HashMap<String, StepOverride>,
    pub effective_force: &'a HashSet<String>,
    pub theme: &'a BivvyTheme,
    pub start: Instant,
    pub run_slots: Option<&'a RunSlotsPolicy>,
}

struct ActiveStep {
    step_display: Box<dyn StepDisplay>,
    needs_force: bool,
    step_interactive: bool,
    step_after_always: bool,
    retry_count: u32,
    fix_history: HashSet<String>,
    was_exclusive: bool,
}

struct PendingRecovery {
    idx: usize,
    active: ActiveStep,
    result: StepResult,
    analysis: FailureAnalysis,
}

enum UiWorkerMessage {
    Waiting {
        step_name: String,
        reason: String,
        detail: String,
    },
    Done(Box<UiWorkerOutcome>),
}

struct UiWorkerOutcome {
    idx: usize,
    outcome: Result<StepResult>,
    elapsed: Duration,
    panicked: bool,
}

struct UiWorkerPanicGuard<'a> {
    tx: mpsc::Sender<UiWorkerMessage>,
    idx: usize,
    step_name: &'a str,
    started: Instant,
    sent: bool,
}

impl<'a> UiWorkerPanicGuard<'a> {
    fn send(mut self, outcome: Result<StepResult>) {
        self.sent = true;
        let _ = self
            .tx
            .send(UiWorkerMessage::Done(Box::new(UiWorkerOutcome {
                idx: self.idx,
                outcome,
                elapsed: self.started.elapsed(),
                panicked: false,
            })));
    }
}

impl Drop for UiWorkerPanicGuard<'_> {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self
                .tx
                .send(UiWorkerMessage::Done(Box::new(UiWorkerOutcome {
                    idx: self.idx,
                    outcome: Err(BivvyError::StepExecutionError {
                        step: self.step_name.to_string(),
                        message: format!(
                            "Step '{}' worker panicked during execution",
                            self.step_name
                        ),
                    }),
                    elapsed: self.started.elapsed(),
                    panicked: true,
                })));
        }
    }
}

struct SharedEnv<'a> {
    workflow_name: Option<&'a str>,
    project_root: &'a Path,
    base_env: &'a HashMap<String, String>,
    process_env: &'a HashMap<String, String>,
    step_base_envs: &'a HashMap<String, HashMap<String, String>>,
    effective_overrides: &'a HashMap<String, StepOverride>,
    secret_patterns: &'a [String],
    log_path: Option<&'a Path>,
    dry_run: bool,
    diagnostic_funnel: bool,
    steps_map: &'a HashMap<String, ResolvedStep>,
    steps_to_run: &'a [String],
    theme: &'a BivvyTheme,
    start: Instant,
    run_slots: Option<&'a RunSlotsPolicy>,
    tree_session: Option<TreeRunSession<'a>>,
}

struct ParallelRunState {
    slot_results: Vec<Option<StepResult>>,
    slot_prepared_tree: Vec<Option<PreparedTreeStep>>,
    reports_by_name: HashMap<String, StepRunReport>,
    all_success: bool,
    has_blocked_steps: bool,
    failed_steps: HashSet<String>,
    blocked_steps: HashSet<String>,
    user_skipped_steps: HashSet<String>,
    satisfied_steps: HashSet<String>,
    named_check_results: HashMap<String, CheckResult>,
    workflow_aborted: bool,
    workflow_cancelled: bool,
    cancel_lock_ids: Vec<String>,
    stop_launching: bool,
    fatal_error: Option<BivvyError>,
}

struct ActionStores<'a> {
    snapshot_store: &'a mut SnapshotStore,
    satisfaction_cache: &'a mut SatisfactionCache,
    tree_result_store: &'a mut Option<TreeResultStore>,
    state: Option<&'a mut StateStore>,
    state_project_id: Option<&'a ProjectId>,
}

impl ParallelRunState {
    fn new(total: usize, reports_by_name: HashMap<String, StepRunReport>) -> Self {
        Self {
            slot_results: (0..total).map(|_| None).collect(),
            slot_prepared_tree: (0..total).map(|_| None).collect(),
            reports_by_name,
            all_success: true,
            has_blocked_steps: false,
            failed_steps: HashSet::new(),
            blocked_steps: HashSet::new(),
            user_skipped_steps: HashSet::new(),
            satisfied_steps: HashSet::new(),
            named_check_results: HashMap::new(),
            workflow_aborted: false,
            workflow_cancelled: false,
            cancel_lock_ids: Vec::new(),
            stop_launching: false,
            fatal_error: None,
        }
    }

    fn apply_action(
        &mut self,
        idx: usize,
        action: StepAction,
        env: &SharedEnv<'_>,
        context: &InterpolationContext,
        stores: &mut ActionStores<'_>,
    ) {
        let step_name = &env.steps_to_run[idx];
        let step = &env.steps_map[step_name];
        let step_base_env = env.step_base_envs.get(step_name).unwrap_or(env.base_env);
        match action {
            StepAction::Completed(result) => {
                self.satisfied_steps.insert(step_name.to_string());
                let record = SatisfactionRecord {
                    satisfied: true,
                    source: crate::state::satisfaction::SatisfactionSource::ExecutionHistory,
                    recorded_at: chrono::Utc::now(),
                    evidence: crate::state::satisfaction::SatisfactionEvidence::HistoricalRun {
                        ran_at: chrono::Utc::now(),
                        exit_code: result.exit_code.unwrap_or(0),
                    },
                    config_hash: None,
                    step_hash: None,
                };
                stores.satisfaction_cache.store(step_name, record);

                if !env.dry_run {
                    if let Some(ref captured) = result.captured_baselines {
                        captured.record_into(stores.snapshot_store);
                    }
                }

                record_step_tree_outcome(
                    env.tree_session.as_ref(),
                    stores.tree_result_store,
                    self.slot_prepared_tree[idx].as_ref(),
                    &result,
                    env.dry_run,
                );

                record_and_persist_step_result(
                    stores.state.as_deref_mut(),
                    stores.state_project_id,
                    &result,
                    env.dry_run,
                );

                self.reports_by_name.insert(
                    step_name.clone(),
                    build_completed_report(
                        step,
                        env.project_root,
                        &result,
                        env.effective_overrides,
                        env.dry_run,
                        context,
                        step_base_env,
                        env.process_env,
                        env.secret_patterns,
                    ),
                );
                self.slot_results[idx] = Some(result);
            }
            StepAction::Skipped(result, category) => {
                match category {
                    SkipCategory::Satisfied => {
                        self.satisfied_steps.insert(step_name.to_string());
                        record_and_persist_step_result(
                            stores.state.as_deref_mut(),
                            stores.state_project_id,
                            &result,
                            env.dry_run,
                        );
                        self.reports_by_name.insert(
                            step_name.clone(),
                            build_skipped_report(
                                step,
                                env.project_root,
                                &result,
                                category,
                                env.effective_overrides,
                                context,
                                step_base_env,
                                env.process_env,
                                env.secret_patterns,
                            ),
                        );
                    }
                    SkipCategory::RequirementNotMet => {
                        self.all_success = false;
                        self.has_blocked_steps = true;
                        self.blocked_steps.insert(step_name.to_string());
                        let message = result
                            .check_result
                            .as_ref()
                            .map(|c| c.description.clone())
                            .unwrap_or_else(|| "Blocked (requirement not met)".to_string());
                        self.reports_by_name.insert(
                            step_name.clone(),
                            build_blocked_report(
                                step,
                                env.project_root,
                                env.effective_overrides,
                                BlockReasonKind::RequirementNotMet,
                                message,
                                context,
                                step_base_env,
                                env.process_env,
                                env.secret_patterns,
                            ),
                        );
                    }
                    SkipCategory::UserDeclined | SkipCategory::DependencySkipped => {
                        self.user_skipped_steps.insert(step_name.to_string());
                        self.reports_by_name.insert(
                            step_name.clone(),
                            build_skipped_report(
                                step,
                                env.project_root,
                                &result,
                                category,
                                env.effective_overrides,
                                context,
                                step_base_env,
                                env.process_env,
                                env.secret_patterns,
                            ),
                        );
                    }
                    SkipCategory::RecoverySkipped | SkipCategory::Other => {
                        if category == SkipCategory::RecoverySkipped {
                            record_step_tree_outcome(
                                env.tree_session.as_ref(),
                                stores.tree_result_store,
                                self.slot_prepared_tree[idx].as_ref(),
                                &result,
                                env.dry_run,
                            );
                            record_and_persist_step_result(
                                stores.state.as_deref_mut(),
                                stores.state_project_id,
                                &result,
                                env.dry_run,
                            );
                        }
                        self.reports_by_name.insert(
                            step_name.clone(),
                            build_skipped_report(
                                step,
                                env.project_root,
                                &result,
                                category,
                                env.effective_overrides,
                                context,
                                step_base_env,
                                env.process_env,
                                env.secret_patterns,
                            ),
                        );
                    }
                }
                self.slot_results[idx] = Some(result);
            }
            StepAction::Failed(result) => {
                record_step_tree_outcome(
                    env.tree_session.as_ref(),
                    stores.tree_result_store,
                    self.slot_prepared_tree[idx].as_ref(),
                    &result,
                    env.dry_run,
                );
                record_and_persist_step_result(
                    stores.state.as_deref_mut(),
                    stores.state_project_id,
                    &result,
                    env.dry_run,
                );
                self.all_success = false;
                if !step.behavior.allow_failure {
                    self.failed_steps.insert(step_name.to_string());
                }
                self.reports_by_name.insert(
                    step_name.clone(),
                    build_failed_report(
                        step,
                        env.project_root,
                        &result,
                        env.effective_overrides,
                        context,
                        step_base_env,
                        env.process_env,
                        env.secret_patterns,
                    ),
                );
                self.slot_results[idx] = Some(result);
            }
            StepAction::Blocked {
                reason_kind,
                message,
            } => {
                self.all_success = false;
                self.has_blocked_steps = true;
                self.blocked_steps.insert(step_name.to_string());
                self.reports_by_name.insert(
                    step_name.clone(),
                    build_blocked_report(
                        step,
                        env.project_root,
                        env.effective_overrides,
                        reason_kind,
                        message,
                        context,
                        step_base_env,
                        env.process_env,
                        env.secret_patterns,
                    ),
                );
            }
            StepAction::RunLocked { message } => {
                self.all_success = false;
                self.has_blocked_steps = true;
                self.blocked_steps.insert(step_name.to_string());
                self.stop_launching = true;
                self.reports_by_name.insert(
                    step_name.clone(),
                    build_blocked_report(
                        step,
                        env.project_root,
                        env.effective_overrides,
                        BlockReasonKind::RunLocked,
                        message,
                        context,
                        step_base_env,
                        env.process_env,
                        env.secret_patterns,
                    ),
                );
            }
            StepAction::Aborted(result) => {
                record_step_tree_outcome(
                    env.tree_session.as_ref(),
                    stores.tree_result_store,
                    self.slot_prepared_tree[idx].as_ref(),
                    &result,
                    env.dry_run,
                );
                record_and_persist_step_result(
                    stores.state.as_deref_mut(),
                    stores.state_project_id,
                    &result,
                    env.dry_run,
                );
                self.reports_by_name.insert(
                    step_name.clone(),
                    build_failed_report(
                        step,
                        env.project_root,
                        &result,
                        env.effective_overrides,
                        context,
                        step_base_env,
                        env.process_env,
                        env.secret_patterns,
                    ),
                );
                self.slot_results[idx] = Some(result);
                self.workflow_aborted = true;
                self.all_success = false;
                self.stop_launching = true;
            }
            StepAction::Cancelled(result) => {
                if let Some(lock_id) = result.cancel_lock_id.clone() {
                    self.cancel_lock_ids.push(lock_id);
                }
                record_and_persist_step_result(
                    stores.state.as_deref_mut(),
                    stores.state_project_id,
                    &result,
                    env.dry_run,
                );
                self.reports_by_name.insert(
                    step_name.clone(),
                    build_cancelled_report(
                        step,
                        env.project_root,
                        &result,
                        env.effective_overrides,
                        context,
                        step_base_env,
                        env.process_env,
                        env.secret_patterns,
                    ),
                );
                self.slot_results[idx] = Some(result);
                self.workflow_cancelled = true;
                self.all_success = false;
                self.stop_launching = true;
            }
        }
    }

    fn build_failure_analysis(
        &self,
        step_name: &str,
        step: &ResolvedStep,
        result: &StepResult,
        env: &SharedEnv<'_>,
    ) -> FailureAnalysis {
        let step_ctx = StepContext {
            name: step_name,
            command: &step.execution.command,
            requires: &step.requires,
            template: None,
        };
        let step_refs: Vec<(&str, &ResolvedStep)> =
            env.steps_map.iter().map(|(n, s)| (n.as_str(), s)).collect();
        let mut outcomes = HashMap::new();
        for r in self.slot_results.iter().flatten() {
            outcomes.insert(r.name.clone(), r.status());
        }
        for s in &self.satisfied_steps {
            outcomes.entry(s.clone()).or_insert(StepStatus::Completed);
        }
        for s in &self.failed_steps {
            outcomes.entry(s.clone()).or_insert(StepStatus::Failed);
        }
        for s in &self.user_skipped_steps {
            outcomes.entry(s.clone()).or_insert(StepStatus::Skipped);
        }
        let ws = diagnostic::WorkflowState {
            steps: &step_refs,
            outcomes: &outcomes,
        };
        analyze_step_failure(result, env.diagnostic_funnel, &step_ctx, &ws)
    }
}

struct CompletionCtx<'a, 'env> {
    env: &'env SharedEnv<'env>,
    context: &'a InterpolationContext,
    run_state: &'a mut ParallelRunState,
    scheduler: &'a mut ParallelScheduler,
    snapshot_store: &'a mut SnapshotStore,
    satisfaction_cache: &'a mut SatisfactionCache,
    tree_result_store: &'a mut Option<TreeResultStore>,
    state: Option<&'a mut StateStore>,
    state_project_id: Option<&'a ProjectId>,
    workflow_display: &'a mut dyn WorkflowDisplay,
    event_bus: &'a mut EventBus,
}

impl CompletionCtx<'_, '_> {
    fn finish_step(
        &mut self,
        idx: usize,
        step_mgr: &StepManager<'_>,
        exec_res: StepExecutionResult,
    ) {
        let total = self.env.steps_to_run.len();
        let action = step_mgr.finalize_execution(exec_res, self.event_bus);
        self.run_state.apply_action(
            idx,
            action,
            self.env,
            self.context,
            &mut ActionStores {
                snapshot_store: self.snapshot_store,
                satisfaction_cache: self.satisfaction_cache,
                tree_result_store: self.tree_result_store,
                state: self.state.as_deref_mut(),
                state_project_id: self.state_project_id,
            },
        );
        self.scheduler.mark_done(idx);
        self.workflow_display.update_progress(
            self.scheduler.done_count(),
            total,
            self.env.start.elapsed(),
        );
    }
}

fn worker_message_priority(msg: &UiWorkerMessage) -> u8 {
    match msg {
        UiWorkerMessage::Waiting { .. } => 0,
        UiWorkerMessage::Done(done)
            if done.panicked
                || matches!(
                    done.outcome,
                    Err(BivvyError::RunLocked { .. }) | Err(BivvyError::SlotUnavailable { .. })
                )
                || matches!(&done.outcome, Ok(res) if res.status() == StepStatus::Cancelled) =>
        {
            1
        }
        UiWorkerMessage::Done(_) => 2,
    }
}

fn emit_step_output_events(step_name: &str, output: Option<&str>, event_bus: &mut EventBus) {
    if let Some(text) = output {
        for line in text.lines() {
            event_bus.emit(&BivvyEvent::StepOutput {
                name: step_name.to_string(),
                stream: "stdout".to_string(),
                line: line.to_string(),
            });
        }
    }
}

fn render_step_outcome_block(
    step_display: &mut dyn StepDisplay,
    step_header: &str,
    status: StepStatus,
    duration: Option<Duration>,
    detail: Option<&str>,
) {
    step_display.finish_and_clear();
    step_display.message(step_header);
    step_display.finish(status, duration, detail);
}

struct WorkerRuntime<'scope, 'env> {
    scope: &'scope std::thread::Scope<'scope, 'env>,
    tx: mpsc::Sender<UiWorkerMessage>,
    active_steps: HashMap<usize, ActiveStep>,
    pending_recovery: VecDeque<PendingRecovery>,
    in_flight_exclusive: bool,
}

impl<'scope, 'env> WorkerRuntime<'scope, 'env> {
    fn launch_active(
        &mut self,
        idx: usize,
        mut active: ActiveStep,
        step_name: &str,
        step: &'env ResolvedStep,
        env: &SharedEnv<'env>,
        context: &InterpolationContext,
    ) {
        let display_command = if step.behavior.sensitive {
            "[SENSITIVE]".to_string()
        } else {
            step.execution.command.clone()
        };
        let may_wait = !env.dry_run && env.run_slots.is_some();
        active
            .step_display
            .begin_execution(&display_command, may_wait);
        let output_callback = active.step_display.live_output_callback();
        let wait_callback: Option<WaitStatusCallback> = if may_wait {
            let display_cb = active.step_display.wait_status_callback();
            let wait_tx = self.tx.clone();
            let step_label = step_name.to_string();
            Some(Arc::new(move |event| {
                if let SlotWaitEvent::Waiting(status) = event {
                    let _ = wait_tx.send(UiWorkerMessage::Waiting {
                        step_name: step_label.clone(),
                        reason: status.reason.category().to_string(),
                        detail: status.message(),
                    });
                }
                if let Some(ref cb) = display_cb {
                    cb(event);
                }
            }))
        } else {
            None
        };
        let capture_output = output_callback.is_none();

        let exec_overrides = resolve_step_exec_overrides(env.effective_overrides.get(step_name));
        let exec_options = ExecutionOptions {
            force: active.needs_force,
            dry_run: env.dry_run,
            capture_output,
            secret_patterns: env.secret_patterns.to_vec(),
            run_lock_workflow: run_lock_workflow_name(env.workflow_name),
            run_lock_log_path: env.log_path.map(Path::to_path_buf),
            run_lock_override: exec_overrides.run_lock,
            timeout_override: exec_overrides.timeout,
            no_output_timeout_override: exec_overrides.no_output_timeout,
            after_always: Some(active.step_after_always),
            run_slots: env.run_slots.cloned(),
            slot_weight_override: exec_overrides.slot_weight,
            wait_callback,
            capture_tree_baseline_branch: env
                .tree_session
                .as_ref()
                .map(|session| session.baseline_branch().to_string()),
        };
        if active.was_exclusive {
            self.in_flight_exclusive = true;
        }
        self.active_steps.insert(idx, active);

        let project_root = env.project_root;
        let step_base_env = env.step_base_envs.get(step_name).unwrap_or(env.base_env);
        let process_env = env.process_env;
        let context_snapshot = context.clone();
        let worker_tx = self.tx.clone();

        self.scope.spawn(move || {
            let guard = UiWorkerPanicGuard {
                tx: worker_tx,
                idx,
                step_name: &step.name,
                started: Instant::now(),
                sent: false,
            };
            let outcome = execute_step(
                step,
                project_root,
                &context_snapshot,
                step_base_env,
                process_env,
                &exec_options,
                output_callback,
            );
            guard.send(outcome);
        });
    }

    fn drain_pending_recovery_as_failed(&mut self, comp: &mut CompletionCtx<'_, 'env>) {
        let total = comp.env.steps_to_run.len();
        while let Some(rem) = self.pending_recovery.pop_front() {
            let rem_name = &comp.env.steps_to_run[rem.idx];
            let rem_step = &comp.env.steps_map[rem_name];
            let rem_mgr = StepManager::new(rem_step, rem_name, rem.idx, total, comp.env.theme);
            comp.finish_step(
                rem.idx,
                &rem_mgr,
                StepExecutionResult {
                    result: rem.result,
                    skipped_by_user: false,
                    aborted: false,
                    cancelled: false,
                },
            );
        }
    }

    fn handle_failed_attempt(
        &mut self,
        idx: usize,
        mut active: ActiveStep,
        result: StepResult,
        step_mgr: &StepManager<'_>,
        comp: &mut CompletionCtx<'_, 'env>,
    ) {
        let step_name = &comp.env.steps_to_run[idx];
        let step = &comp.env.steps_map[step_name];
        let step_header = step_mgr.step_header_text();
        let step_indent = step_mgr.step_indent();
        let output_mode = active.step_display.output_mode();

        let termination_detail = result.termination_reason.map(|r| r.description());
        render_step_outcome_block(
            active.step_display.as_mut(),
            &step_header,
            StepStatus::Failed,
            Some(result.duration),
            termination_detail.as_deref(),
        );

        let analysis = comp
            .run_state
            .build_failure_analysis(step_name, step, &result, comp.env);
        let output_was_streamed =
            !active.step_display.is_interactive() && output_mode == OutputMode::Verbose;
        if !output_was_streamed {
            active.step_display.show_error_block(
                &step.execution.command,
                &analysis.combined_output,
                analysis.hint.as_deref(),
                step_indent,
            );
        }

        report_after_hook_errors(
            step_name,
            &result.after_hook_errors,
            step_indent,
            active.step_display.as_mut(),
            comp.event_bus,
        );

        let finalize_directly = step.behavior.allow_failure
            || comp.run_state.stop_launching
            || (!active.step_interactive && active.retry_count >= step.execution.retry);
        if finalize_directly {
            comp.finish_step(
                idx,
                step_mgr,
                StepExecutionResult {
                    result,
                    skipped_by_user: false,
                    aborted: false,
                    cancelled: false,
                },
            );
        } else if active.retry_count < step.execution.retry {
            active.retry_count += 1;
            active.step_display.message(&format!(
                "[{}] Retrying... (attempt {}/{})",
                step_name,
                active.retry_count + 1,
                step.execution.retry + 1
            ));
            self.launch_active(idx, active, step_name, step, comp.env, comp.context);
        } else if active.retry_count >= MAX_STEP_ATTEMPTS {
            warn!(
                "Step '{}' exceeded max recovery attempts ({})",
                step_name, MAX_STEP_ATTEMPTS
            );
            comp.finish_step(
                idx,
                step_mgr,
                StepExecutionResult {
                    result,
                    skipped_by_user: false,
                    aborted: false,
                    cancelled: false,
                },
            );
        } else {
            self.pending_recovery.push_back(PendingRecovery {
                idx,
                active,
                result,
                analysis,
            });
        }
    }

    fn handle_worker_done(
        &mut self,
        done: UiWorkerOutcome,
        ui: &mut dyn UserInterface,
        comp: &mut CompletionCtx<'_, 'env>,
    ) {
        let Some(mut active) = self.active_steps.remove(&done.idx) else {
            return;
        };
        if active.was_exclusive {
            self.in_flight_exclusive = false;
        }
        if done.panicked {
            active.step_display.finish_and_clear();
            comp.run_state.all_success = false;
            comp.run_state.stop_launching = true;
            comp.scheduler.mark_done(done.idx);
            return;
        }

        let total = comp.env.steps_to_run.len();
        let step_name = &comp.env.steps_to_run[done.idx];
        let step = &comp.env.steps_map[step_name];
        let step_mgr = StepManager::new(step, step_name, done.idx, total, comp.env.theme);
        let step_header = step_mgr.step_header_text();
        let step_indent = step_mgr.step_indent();

        let mut result = match done.outcome {
            Ok(result) => result,
            Err(e @ BivvyError::RunLocked { .. }) => {
                active.step_display.finish_and_clear();
                let action = step_mgr.handle_run_locked(e.to_string(), ui, comp.event_bus);
                comp.run_state.apply_action(
                    done.idx,
                    action,
                    comp.env,
                    comp.context,
                    &mut ActionStores {
                        snapshot_store: comp.snapshot_store,
                        satisfaction_cache: comp.satisfaction_cache,
                        tree_result_store: comp.tree_result_store,
                        state: comp.state.as_deref_mut(),
                        state_project_id: comp.state_project_id,
                    },
                );
                comp.scheduler.mark_done(done.idx);
                comp.workflow_display.update_progress(
                    comp.scheduler.done_count(),
                    total,
                    comp.env.start.elapsed(),
                );
                return;
            }
            Err(e @ BivvyError::SlotUnavailable { .. }) => {
                active.step_display.finish_and_clear();
                let action = step_mgr.handle_slot_unavailable(e.to_string(), ui, comp.event_bus);
                comp.run_state.apply_action(
                    done.idx,
                    action,
                    comp.env,
                    comp.context,
                    &mut ActionStores {
                        snapshot_store: comp.snapshot_store,
                        satisfaction_cache: comp.satisfaction_cache,
                        tree_result_store: comp.tree_result_store,
                        state: comp.state.as_deref_mut(),
                        state_project_id: comp.state_project_id,
                    },
                );
                comp.scheduler.mark_done(done.idx);
                comp.workflow_display.update_progress(
                    comp.scheduler.done_count(),
                    total,
                    comp.env.start.elapsed(),
                );
                return;
            }
            Err(e) => {
                let step_base_env = comp
                    .env
                    .step_base_envs
                    .get(step_name)
                    .unwrap_or(comp.env.base_env);
                let merged_env = crate::steps::executor::build_step_env_lenient(
                    step,
                    comp.env.project_root,
                    step_base_env,
                    comp.env.process_env,
                );
                let masker = build_json_secret_masker(&merged_env, comp.env.secret_patterns);
                let safe_error = crate::steps::executor::sanitize_step_error(
                    &e,
                    step.behavior.sensitive,
                    &masker,
                );
                warn!("Step '{}' errored: {}", step_name, safe_error);
                StepResult::failure(step_name, done.elapsed, safe_error, None)
            }
        };
        if !comp.env.dry_run {
            result.attempts = active.retry_count + 1;
        }

        emit_step_output_events(step_name, result.output.as_deref(), comp.event_bus);

        match result.status() {
            StepStatus::Completed => {
                let detail = (active.retry_count > 0)
                    .then(|| format!("succeeded on retry (attempt {})", active.retry_count + 1));
                render_step_outcome_block(
                    active.step_display.as_mut(),
                    &step_header,
                    StepStatus::Completed,
                    Some(result.duration),
                    detail.as_deref(),
                );
                report_after_hook_errors(
                    step_name,
                    &result.after_hook_errors,
                    step_indent,
                    active.step_display.as_mut(),
                    comp.event_bus,
                );
                let mut final_res = result;
                final_res.recovery_detail = detail;
                comp.finish_step(
                    done.idx,
                    &step_mgr,
                    StepExecutionResult {
                        result: final_res,
                        skipped_by_user: false,
                        aborted: false,
                        cancelled: false,
                    },
                );
            }
            StepStatus::Skipped => {
                render_step_outcome_block(
                    active.step_display.as_mut(),
                    &step_header,
                    StepStatus::Skipped,
                    None,
                    None,
                );
                comp.finish_step(
                    done.idx,
                    &step_mgr,
                    StepExecutionResult {
                        result,
                        skipped_by_user: false,
                        aborted: false,
                        cancelled: false,
                    },
                );
            }
            StepStatus::Cancelled => {
                render_step_outcome_block(
                    active.step_display.as_mut(),
                    &step_header,
                    StepStatus::Cancelled,
                    Some(result.duration),
                    None,
                );
                report_after_hook_errors(
                    step_name,
                    &result.after_hook_errors,
                    step_indent,
                    active.step_display.as_mut(),
                    comp.event_bus,
                );
                comp.finish_step(
                    done.idx,
                    &step_mgr,
                    StepExecutionResult {
                        result,
                        skipped_by_user: false,
                        aborted: false,
                        cancelled: true,
                    },
                );
            }
            StepStatus::Failed => {
                self.handle_failed_attempt(done.idx, active, result, &step_mgr, comp);
            }
            _ => {
                active.step_display.finish_and_clear();
                comp.finish_step(
                    done.idx,
                    &step_mgr,
                    StepExecutionResult {
                        result,
                        skipped_by_user: false,
                        aborted: false,
                        cancelled: false,
                    },
                );
            }
        }
    }

    fn process_one_recovery(
        &mut self,
        mut rec: PendingRecovery,
        ui: &mut dyn UserInterface,
        comp: &mut CompletionCtx<'_, 'env>,
    ) {
        let total = comp.env.steps_to_run.len();
        let step_name = &comp.env.steps_to_run[rec.idx];
        let step = &comp.env.steps_map[step_name];
        let step_mgr = StepManager::new(step, step_name, rec.idx, total, comp.env.theme);
        let step_indent = step_mgr.step_indent();
        let step_base_env = comp
            .env
            .step_base_envs
            .get(step_name)
            .unwrap_or(comp.env.base_env);

        let mut skipped_by_user = false;
        let mut aborted = false;
        let mut final_result: Option<StepResult> = None;

        let failure = FailureContext {
            result: rec.result,
            combined_output: &rec.analysis.combined_output,
            fix: rec.analysis.fix,
            hint: rec.analysis.hint,
            resolutions: &rec.analysis.resolutions,
            diagnostic_funnel: comp.env.diagnostic_funnel,
        };
        let mut outcome = RecoveryOutcome {
            fix_history: &mut rec.active.fix_history,
            retry_count: &mut rec.active.retry_count,
            skipped_by_user: &mut skipped_by_user,
            aborted: &mut aborted,
            final_result: &mut final_result,
        };

        let menu_res = handle_recovery_menu(
            RecoveryStep {
                step,
                name: step_name,
                indent: step_indent,
            },
            failure,
            &mut outcome,
            RecoveryEnv {
                project_root: comp.env.project_root,
                base_env: step_base_env,
                process_env: comp.env.process_env,
            },
            StepRunUi {
                ui,
                step_display: rec.active.step_display.as_mut(),
                event_bus: comp.event_bus,
            },
        );

        match menu_res {
            Err(e) => {
                if comp.run_state.fatal_error.is_none() {
                    comp.run_state.fatal_error = Some(e);
                }
                comp.run_state.stop_launching = true;
            }
            Ok(()) => {
                if let Some(result) = final_result {
                    comp.finish_step(
                        rec.idx,
                        &step_mgr,
                        StepExecutionResult {
                            result,
                            skipped_by_user,
                            aborted,
                            cancelled: false,
                        },
                    );
                    if comp.run_state.workflow_aborted {
                        self.drain_pending_recovery_as_failed(comp);
                    }
                } else {
                    self.launch_active(
                        rec.idx,
                        rec.active,
                        step_name,
                        step,
                        comp.env,
                        comp.context,
                    );
                }
            }
        }
    }
}

impl<'a> WorkflowRunner<'a> {
    pub(super) fn run_with_ui_parallel(
        &mut self,
        run: ParallelUiRun<'_>,
        inputs: RunInputs<'_>,
        channels: RunChannels<'_>,
    ) -> Result<WorkflowResult> {
        let ParallelUiRun {
            ctx,
            workflow_name,
            resolved_workflow,
            plan,
            ordered_names,
            reports_by_name,
            step_base_envs,
            workflow_non_interactive,
            effective_overrides,
            effective_force,
            theme,
            start,
            run_slots,
        } = run;
        let RunContext {
            options,
            interpolation,
            project_root,
            base_env,
            process_env,
        } = *ctx;
        let RunInputs {
            mut gap_checker,
            mut state,
            satisfaction_cache,
        } = inputs;
        let RunChannels {
            ui,
            workflow_display,
            event_bus,
        } = channels;

        let max_parallel = self.config.settings.execution.max_parallel.max(1);
        let total = plan.steps_to_run.len();
        let mut context = interpolation.clone();
        let mut scheduler =
            ParallelScheduler::with_overrides(&plan.steps_to_run, &self.steps, effective_overrides);
        let mut run_state = ParallelRunState::new(total, reports_by_name);

        let tree_session = TreeRunSession::try_new(
            &self.config.settings.state,
            project_root,
            workflow_name,
            options.active_environment.as_deref(),
        );
        let env = SharedEnv {
            workflow_name,
            project_root,
            base_env,
            process_env,
            step_base_envs,
            effective_overrides,
            secret_patterns: &self.config.settings.env_vars.secret_env,
            log_path: options.log_path.as_deref(),
            dry_run: options.dry_run,
            diagnostic_funnel: options.diagnostic_funnel,
            steps_map: &self.steps,
            steps_to_run: &plan.steps_to_run,
            theme,
            start,
            run_slots,
            tree_session,
        };
        let snapshot_store = &mut self.snapshot_store;
        let tree_result_store = &mut self.tree_result_store;
        let state_project_id = self.state_project_id.as_ref();
        let global_after_always = self.config.settings.defaults.after_always;
        let global_reuse_recorded = self.config.settings.defaults.reuse_recorded_result;
        let state_settings = &self.config.settings.state;

        workflow_display.start_progress(total);

        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel::<UiWorkerMessage>();
            let mut runtime = WorkerRuntime {
                scope,
                tx,
                active_steps: HashMap::new(),
                pending_recovery: VecDeque::new(),
                in_flight_exclusive: false,
            };
            let mut deferred_exclusive: Vec<usize> = Vec::new();
            let mut deferred_prompt: Vec<usize> = Vec::new();

            while !scheduler.is_complete() {
                while !run_state.stop_launching
                    && runtime.pending_recovery.is_empty()
                    && runtime.active_steps.len() < max_parallel
                {
                    let Some(idx) = scheduler.pop_ready() else {
                        break;
                    };
                    let step_name = &env.steps_to_run[idx];
                    let Some(step) = env.steps_map.get(step_name) else {
                        run_state.fatal_error = Some(BivvyError::ConfigValidationError {
                            message: format!("Step '{}' not found in resolved steps", step_name),
                        });
                        run_state.stop_launching = true;
                        break;
                    };

                    let step_after_always = effective_after_always(
                        step,
                        step_name,
                        effective_overrides,
                        resolved_workflow.step_after_always_default(step_name),
                        global_after_always,
                    );
                    let exec_overrides =
                        resolve_step_exec_overrides(effective_overrides.get(step_name));
                    let needs_exclusive = step_requires_exclusive_guard(
                        step,
                        exec_overrides.run_lock,
                        step_after_always,
                        options.dry_run,
                    );
                    if needs_exclusive && runtime.in_flight_exclusive {
                        deferred_exclusive.push(idx);
                        continue;
                    }

                    let mut step_display = workflow_display.begin_step(idx, total);
                    step_display.set_parallel_label(step_name);
                    let step_mgr = StepManager::new(step, step_name, idx, total, theme);
                    let step_non_interactive = workflow_non_interactive
                        || resolved_workflow.step_non_interactive(step_name);
                    let step_interactive = ui.is_interactive() && !step_non_interactive;
                    let step_base_env = step_base_envs.get(step_name).unwrap_or(base_env);

                    let step_requires_passed =
                        effective_requires_passed(step, step_name, effective_overrides);
                    let required_steps_gate = evaluate_required_steps_gate(
                        &step_requires_passed,
                        &RequiredStepsEvalContext {
                            state_settings,
                            tree_session: env.tree_session.as_ref(),
                            all_steps: env.steps_map,
                            step_overrides: effective_overrides,
                            interpolation: &context,
                            step_base_envs,
                            base_env,
                            process_env,
                        },
                        tree_result_store,
                    );
                    let step_reuse_recorded = effective_recorded_result_reuse(
                        step,
                        step_name,
                        effective_overrides,
                        global_reuse_recorded,
                        state_settings.is_tree_mode(),
                        options.fresh,
                    );
                    let prepared_tree = env.tree_session.as_ref().and_then(|session| {
                        session.prepare_step(
                            step,
                            effective_overrides,
                            &context,
                            step_base_env,
                            process_env,
                        )
                    });
                    let tree_outcome = evaluate_step_tree_outcome(
                        env.tree_session.as_ref(),
                        tree_result_store,
                        prepared_tree.as_ref(),
                        options.dry_run,
                        step_reuse_recorded,
                    );
                    run_state.slot_prepared_tree[idx] = prepared_tree;

                    let exec_opts = StepExecutionOptions {
                        dry_run: options.dry_run,
                        interactive: step_interactive,
                        diagnostic_funnel: options.diagnostic_funnel,
                        project_root,
                        workflow_name,
                        log_path: options.log_path.as_deref(),
                        base_env: step_base_env,
                        process_env,
                        force_steps: effective_force,
                        force_all: options.force_all,
                        provided_requirements: &options.provided_requirements,
                        after_always: step_after_always,
                        secret_patterns: env.secret_patterns,
                        run_slots: env.run_slots,
                        tree_outcome: tree_outcome.as_ref(),
                        required_steps_gate: required_steps_gate.as_ref(),
                        capture_tree_baseline_branch: env
                            .tree_session
                            .as_ref()
                            .map(|session| session.baseline_branch()),
                    };

                    let existing_results: Vec<StepResult> = Vec::new();
                    let snapshot = WorkflowSnapshot {
                        steps: env.steps_map,
                        results: &existing_results,
                        failed_steps: &run_state.failed_steps,
                        blocked_steps: &run_state.blocked_steps,
                        user_skipped_steps: &run_state.user_skipped_steps,
                        satisfied_steps: &run_state.satisfied_steps,
                    };

                    let prepared = step_mgr.prepare(
                        &exec_opts,
                        StepExecState {
                            context: &mut context,
                            step_overrides: effective_overrides,
                            gap_checker: &mut gap_checker,
                            snapshot_store,
                            state: state.as_deref(),
                            satisfaction_cache,
                            named_check_results: &mut run_state.named_check_results,
                        },
                        &snapshot,
                        StepRunChannels {
                            ui,
                            step_display: step_display.as_mut(),
                            event_bus,
                        },
                        !runtime.active_steps.is_empty(),
                        false,
                    );

                    match prepared {
                        Err(e) => {
                            if run_state.fatal_error.is_none() {
                                run_state.fatal_error = Some(e);
                            }
                            run_state.stop_launching = true;
                            break;
                        }
                        Ok(PreparedStep::DeferredForPrompt) => {
                            deferred_prompt.push(idx);
                            continue;
                        }
                        Ok(PreparedStep::Finished(action)) => {
                            run_state.apply_action(
                                idx,
                                *action,
                                &env,
                                &context,
                                &mut ActionStores {
                                    snapshot_store,
                                    satisfaction_cache,
                                    tree_result_store,
                                    state: state.as_deref_mut(),
                                    state_project_id,
                                },
                            );
                            scheduler.mark_done(idx);
                            workflow_display.update_progress(
                                scheduler.done_count(),
                                total,
                                start.elapsed(),
                            );
                        }
                        Ok(PreparedStep::ReadyToRun { needs_force }) => {
                            let active = ActiveStep {
                                step_display,
                                needs_force,
                                step_interactive,
                                step_after_always,
                                retry_count: 0,
                                fix_history: HashSet::new(),
                                was_exclusive: needs_exclusive,
                            };
                            runtime.launch_active(idx, active, step_name, step, &env, &context);
                        }
                    }
                }

                if runtime.active_steps.is_empty() {
                    let mut comp = CompletionCtx {
                        env: &env,
                        context: &context,
                        run_state: &mut run_state,
                        scheduler: &mut scheduler,
                        snapshot_store,
                        satisfaction_cache,
                        tree_result_store,
                        state: state.as_deref_mut(),
                        state_project_id,
                        workflow_display,
                        event_bus,
                    };
                    if comp.run_state.stop_launching {
                        runtime.drain_pending_recovery_as_failed(&mut comp);
                        break;
                    }
                    if let Some(rec) = runtime.pending_recovery.pop_front() {
                        runtime.process_one_recovery(rec, ui, &mut comp);
                        if comp.run_state.stop_launching {
                            runtime.drain_pending_recovery_as_failed(&mut comp);
                            break;
                        }
                        if runtime.pending_recovery.is_empty() {
                            if runtime.active_steps.is_empty() {
                                for idx in deferred_prompt.drain(..) {
                                    comp.scheduler.push_ready(idx);
                                }
                            }
                            if !runtime.in_flight_exclusive {
                                for idx in deferred_exclusive.drain(..) {
                                    comp.scheduler.push_ready(idx);
                                }
                            }
                        }
                        continue;
                    }

                    for idx in deferred_prompt.drain(..) {
                        comp.scheduler.push_ready(idx);
                    }
                    for idx in deferred_exclusive.drain(..) {
                        comp.scheduler.push_ready(idx);
                    }
                    if !comp.scheduler.has_ready() {
                        break;
                    }
                    continue;
                }

                let Ok(first_msg) = rx.recv() else {
                    break;
                };
                let mut message_batch = vec![first_msg];
                while let Ok(more) = rx.try_recv() {
                    message_batch.push(more);
                }
                message_batch.sort_by_key(worker_message_priority);

                {
                    let mut comp = CompletionCtx {
                        env: &env,
                        context: &context,
                        run_state: &mut run_state,
                        scheduler: &mut scheduler,
                        snapshot_store,
                        satisfaction_cache,
                        tree_result_store,
                        state: state.as_deref_mut(),
                        state_project_id,
                        workflow_display,
                        event_bus,
                    };
                    for msg in message_batch {
                        match msg {
                            UiWorkerMessage::Waiting {
                                step_name,
                                reason,
                                detail,
                            } => {
                                comp.event_bus.emit(&BivvyEvent::StepWaiting {
                                    name: step_name,
                                    reason,
                                    detail,
                                });
                            }
                            UiWorkerMessage::Done(done) => {
                                runtime.handle_worker_done(*done, ui, &mut comp);
                            }
                        }
                    }
                }

                if !runtime.in_flight_exclusive && runtime.pending_recovery.is_empty() {
                    for idx in deferred_exclusive.drain(..) {
                        scheduler.push_ready(idx);
                    }
                }
                if runtime.active_steps.is_empty() && runtime.pending_recovery.is_empty() {
                    for idx in deferred_prompt.drain(..) {
                        scheduler.push_ready(idx);
                    }
                }
            }
        });

        if !options.dry_run {
            if let Err(e) = satisfaction_cache.flush() {
                tracing::warn!("Failed to flush satisfaction cache: {}", e);
            }
        }

        workflow_display.finish_progress();

        if let Some(err) = run_state.fatal_error {
            return Err(err);
        }

        record_remaining_pending(
            &plan.steps_to_run,
            &self.steps,
            project_root,
            effective_overrides,
            &context,
            step_base_envs,
            base_env,
            process_env,
            &self.config.settings.env_vars.secret_env,
            &mut run_state.reports_by_name,
        );

        let results: Vec<StepResult> = run_state.slot_results.into_iter().flatten().collect();
        let mut all_skipped: Vec<String> = plan.flag_skipped.into_iter().collect();
        all_skipped.extend(plan.env_skipped);

        let steps_run = results.len();
        let steps_skipped_count = all_skipped.len();
        let duration = start.elapsed();

        event_bus.emit(&BivvyEvent::WorkflowCompleted {
            name: run_event_workflow_name(workflow_name),
            success: run_state.all_success,
            aborted: run_state.workflow_aborted,
            cancelled: run_state.workflow_cancelled,
            steps_run,
            steps_skipped: steps_skipped_count,
            duration_ms: duration.as_millis() as u64,
        });

        let step_reports = ordered_names
            .iter()
            .filter_map(|name| run_state.reports_by_name.remove(name))
            .collect();

        Ok(WorkflowResult {
            workflow: run_event_workflow_name(workflow_name),
            steps: results,
            skipped: all_skipped,
            duration,
            success: run_state.all_success,
            aborted: run_state.workflow_aborted,
            cancelled: run_state.workflow_cancelled,
            cancel_lock_ids: run_state.cancel_lock_ids,
            step_reports,
            has_blocked_steps: run_state.has_blocked_steps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_done(idx: usize, outcome: Result<StepResult>, panicked: bool) -> UiWorkerMessage {
        UiWorkerMessage::Done(Box::new(UiWorkerOutcome {
            idx,
            outcome,
            elapsed: Duration::from_millis(5),
            panicked,
        }))
    }

    #[test]
    fn worker_message_priority_ranks_waiting_before_fatal_before_normal() {
        let normal_ok = make_done(
            0,
            Ok(StepResult::success(
                "ok",
                Duration::from_millis(10),
                Some(0),
                None,
            )),
            false,
        );
        let normal_fail = make_done(
            1,
            Ok(StepResult::failure(
                "fail",
                Duration::from_millis(10),
                "boom".to_string(),
                None,
            )),
            false,
        );
        let waiting = UiWorkerMessage::Waiting {
            step_name: "heavy".to_string(),
            reason: "slots".to_string(),
            detail: "waiting".to_string(),
        };
        let run_locked = make_done(
            2,
            Err(BivvyError::RunLocked {
                step: "other".to_string(),
                workflow: "default".to_string(),
                pid: 42,
            }),
            false,
        );
        let slot_unavail = make_done(
            3,
            Err(BivvyError::SlotUnavailable {
                message: "no slot".to_string(),
            }),
            false,
        );
        let cancelled = make_done(
            4,
            Ok(StepResult::cancelled(
                "cancel",
                Duration::from_millis(5),
                None,
                None,
            )),
            false,
        );
        let panicked = make_done(
            5,
            Err(BivvyError::StepExecutionError {
                step: "panic".to_string(),
                message: "panicked".to_string(),
            }),
            true,
        );

        assert_eq!(worker_message_priority(&waiting), 0);
        assert_eq!(worker_message_priority(&run_locked), 1);
        assert_eq!(worker_message_priority(&slot_unavail), 1);
        assert_eq!(worker_message_priority(&cancelled), 1);
        assert_eq!(worker_message_priority(&panicked), 1);
        assert_eq!(worker_message_priority(&normal_ok), 2);
        assert_eq!(worker_message_priority(&normal_fail), 2);

        let mut batch = [
            normal_fail,
            waiting,
            slot_unavail,
            normal_ok,
            run_locked,
            cancelled,
        ];
        batch.sort_by_key(worker_message_priority);
        let priorities: Vec<u8> = batch.iter().map(worker_message_priority).collect();
        assert_eq!(priorities, [0, 1, 1, 1, 2, 2]);
        assert!(matches!(
            &batch[0],
            UiWorkerMessage::Waiting { step_name, .. } if step_name == "heavy"
        ));
        assert!(matches!(
            &batch[1],
            UiWorkerMessage::Done(done) if matches!(done.outcome, Err(BivvyError::SlotUnavailable { .. }))
        ));
        assert!(matches!(
            &batch[2],
            UiWorkerMessage::Done(done) if matches!(done.outcome, Err(BivvyError::RunLocked { .. }))
        ));
        assert!(matches!(
            &batch[3],
            UiWorkerMessage::Done(done) if matches!(&done.outcome, Ok(res) if res.status() == StepStatus::Cancelled)
        ));
    }
}
