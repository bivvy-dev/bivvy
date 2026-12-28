//! Parallel execution engine for `WorkflowRunner::run_with_progress`.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::{Check, CheckResult};
use crate::config::ResolvedWorkflow;
use crate::error::{BivvyError, Result};
use crate::requirements::checker::GapChecker;
use crate::state::StateStore;
use crate::steps::{execute_step, ExecutionOptions, ResolvedStep, StepResult, StepStatus};

use super::decision;
use super::plan::ExecutionPlan;
use super::prerequisites::{SilentProvider, ToolsWithoutAsking};
use super::required_steps::{RequiredStepsCheck, RequiredStepsVerdict, StartRefusal};
use super::result_reuse::{ResultSession, RunScope};
use super::run_progress::StepVisit;
use super::run_slots::RunSlotsPolicy;
use super::satisfaction::collect_named_check_results;
use super::scheduler::ParallelScheduler;
use super::skip_decision::{decide_skip, SkipInputs, StepHistory};
use super::step_input_scope::StepInputScope;
use super::tool_lookup::ToolsOnDemand;
use super::workflow::{
    note_attempt, persist_step_state, record_and_persist_satisfied, record_step_state,
    run_event_workflow_name, run_lock_workflow_name, RunContext, RunProgress, RunTally,
    WorkflowResult, WorkflowRunner,
};

/// Return whether executing `step` requires process-wide exclusive lock/signal state.
pub(super) fn step_requires_exclusive_guard(
    step: &ResolvedStep,
    run_lock_override: Option<bool>,
    after_always: bool,
    dry_run: bool,
) -> bool {
    if dry_run {
        return false;
    }
    let use_run_lock = run_lock_override.unwrap_or(step.behavior.run_lock);
    let needs_interrupt_guard = !use_run_lock && after_always && !step.hooks.after.is_empty();
    use_run_lock || needs_interrupt_guard
}

/// Bundled arguments for [`WorkflowRunner::run_with_progress_parallel`].
pub(super) struct ParallelProgressRun<'a> {
    pub ctx: &'a RunContext<'a>,
    pub workflow_name: Option<&'a str>,
    pub resolved_workflow: &'a ResolvedWorkflow,
    pub plan: ExecutionPlan,
    pub step_base_envs: &'a HashMap<String, HashMap<String, String>>,
    pub start: Instant,
    pub run_slots: Option<&'a RunSlotsPolicy>,
}

struct WorkerOutcome {
    idx: usize,
    outcome: Result<StepResult>,
    elapsed: Duration,
    was_exclusive: bool,
    panicked: bool,
}

struct WorkerPanicGuard<'a> {
    tx: mpsc::Sender<WorkerOutcome>,
    idx: usize,
    step_name: &'a str,
    started: Instant,
    was_exclusive: bool,
    sent: bool,
}

impl<'a> WorkerPanicGuard<'a> {
    fn send(mut self, outcome: Result<StepResult>) {
        self.sent = true;
        let _ = self.tx.send(WorkerOutcome {
            idx: self.idx,
            outcome,
            elapsed: self.started.elapsed(),
            was_exclusive: self.was_exclusive,
            panicked: false,
        });
    }
}

impl Drop for WorkerPanicGuard<'_> {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.tx.send(WorkerOutcome {
                idx: self.idx,
                outcome: Err(BivvyError::StepExecutionError {
                    step: self.step_name.to_string(),
                    message: format!("Step '{}' worker panicked during execution", self.step_name),
                }),
                elapsed: self.started.elapsed(),
                was_exclusive: self.was_exclusive,
                panicked: true,
            });
        }
    }
}

impl<'a> WorkflowRunner<'a> {
    pub(super) fn run_with_progress_parallel(
        &mut self,
        run: ParallelProgressRun<'_>,
        mut gap_checker: Option<&mut GapChecker<'_>>,
        mut state: Option<&mut StateStore>,
        mut on_progress: impl FnMut(RunProgress<'_>),
    ) -> Result<WorkflowResult> {
        let ParallelProgressRun {
            ctx,
            workflow_name,
            resolved_workflow,
            plan,
            step_base_envs,
            start,
            run_slots,
        } = run;
        let RunContext {
            options,
            interpolation: context,
            project_root,
            base_env,
            ..
        } = *ctx;

        let max_parallel = self.config.settings.execution.max_parallel.max(1);
        let workflow_forced = resolved_workflow.forced_steps();
        let step_overrides = resolved_workflow.step_overrides_map();
        let total = plan.steps_to_run.len();

        let mut scheduler =
            ParallelScheduler::with_overrides(&plan.steps_to_run, &self.steps, &step_overrides);
        let mut slot_results: Vec<Option<StepResult>> = (0..total).map(|_| None).collect();
        let mut tally = RunTally::default();
        let mut workflow_cancelled = false;
        let mut cancel_lock_ids = Vec::new();
        let mut stop_launching = false;
        let mut fatal_error: Option<BivvyError> = None;
        let mut refused: HashMap<usize, StartRefusal> = HashMap::new();

        let recorded_results = ResultSession::new(
            self.step_results.clone(),
            RunScope::for_run(
                self.config,
                &self.steps,
                ctx,
                workflow_name,
                &step_overrides,
                step_base_envs,
            ),
        )?
        .with_baselines(self.snapshot_store.run_baselines())
        .with_snapshots(&self.snapshot_store)
        .with_plan(&resolved_workflow.step_names(), &plan.steps_to_run);
        let tools = SilentProvider {
            session: &recorded_results,
            options,
            installer: &self.installer,
        };
        let steps_map = &self.steps;
        let snapshot_store = &mut self.snapshot_store;
        let state_project_id = self.state_project_id.as_ref();
        let mut named_check_results: HashMap<String, CheckResult> = HashMap::new();
        let secret_patterns = &self.config.settings.env_vars.secret_env;
        let global_after_always = self.config.settings.defaults.after_always;

        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel::<WorkerOutcome>();
            let mut in_flight: usize = 0;
            let mut in_flight_exclusive = false;

            while !scheduler.is_complete() {
                while !stop_launching && in_flight < max_parallel {
                    let Some(idx) = scheduler.pop_ready() else {
                        break;
                    };
                    let step_name = &plan.steps_to_run[idx];
                    let Some(step) = steps_map.get(step_name) else {
                        fatal_error = Some(BivvyError::ConfigValidationError {
                            message: format!("Step '{}' not found in resolved steps", step_name),
                        });
                        stop_launching = true;
                        break;
                    };

                    let step_forced = options.should_force(step_name)
                        || workflow_forced.contains(step_name)
                        || step.behavior.force;
                    let step_base_env = step_base_envs.get(step_name).unwrap_or(base_env);

                    let progress = recorded_results.progress();
                    let tools_of_required_steps =
                        ToolsOnDemand::new(&recorded_results, gap_checker.as_deref_mut());
                    let verdict = match refused.remove(&idx) {
                        Some(refusal) => RequiredStepsVerdict::from(refusal),
                        None => RequiredStepsCheck {
                            session: &recorded_results,
                            interpolation: context,
                            snapshot_store,
                            state: state.as_deref(),
                            interactive: false,
                            tools: &tools_of_required_steps,
                        }
                        .check(step),
                    };
                    match verdict {
                        RequiredStepsVerdict::Met => {}
                        RequiredStepsVerdict::RunFirst(first) => {
                            let first = progress.pending_positions(&first, &plan.steps_to_run);
                            scheduler.run_first(&first, idx);
                            continue;
                        }
                        RequiredStepsVerdict::Blocked(block) => {
                            let fail_result = StepResult::blocked(step_name, block.message());
                            tally.record_blocked(&fail_result, progress, &mut on_progress);
                            slot_results[idx] = Some(fail_result);
                            scheduler.mark_done(idx);
                            continue;
                        }
                    }

                    if decision::blocked_by_failure(step, &tally.failed_steps) {
                        progress.note(step_name, StepVisit::Blocked);
                        on_progress(RunProgress::StepSkipped { name: step_name });
                        tally.has_problem = true;
                        tally.failed_steps.insert(step_name.clone());
                        scheduler.mark_done(idx);
                        continue;
                    }

                    let exec_overrides =
                        decision::resolve_step_exec_overrides(step_overrides.get(step_name));
                    let step_after_always = decision::effective_after_always(
                        step,
                        step_name,
                        &step_overrides,
                        resolved_workflow.step_after_always_default(step_name),
                        global_after_always,
                    );
                    let needs_exclusive = step_requires_exclusive_guard(
                        step,
                        exec_overrides.run_lock,
                        step_after_always,
                        options.dry_run,
                    );
                    if needs_exclusive && in_flight_exclusive {
                        scheduler.defer(idx);
                        continue;
                    }

                    let own_tools =
                        ToolsOnDemand::new(&recorded_results, gap_checker.as_deref_mut());
                    let input_scope = StepInputScope {
                        session: &recorded_results,
                        step,
                        interpolation: context,
                        interactive: false,
                        tools: &own_tools,
                    };
                    if let Some(precondition) = step.execution.effective_precondition() {
                        let mut evaluator =
                            CheckEvaluator::new(project_root, context, snapshot_store)
                                .with_step(step_name)
                                .with_step_inputs(&step.inputs)
                                .with_input_scope(&input_scope)
                                .with_search_path(recorded_results.check_search_path(step))
                                .with_command_observer(&recorded_results);
                        if let Some(wf) = workflow_name {
                            evaluator = evaluator.with_workflow(wf);
                        }
                        let precond_result = evaluator.evaluate(&precondition);
                        if !precond_result.passed_check() {
                            match tools.provide_for_precondition(step, gap_checker.as_deref_mut()) {
                                ToolsWithoutAsking::Unchanged => {}
                                ToolsWithoutAsking::Activated => {
                                    scheduler.push_ready(idx);
                                    continue;
                                }
                                ToolsWithoutAsking::Blocked(reason) => {
                                    let blocked = StepResult::blocked(step_name, reason.message());
                                    tally.record_blocked(&blocked, progress, &mut on_progress);
                                    slot_results[idx] = Some(blocked);
                                    scheduler.mark_done(idx);
                                    continue;
                                }
                            }
                            let fail_result = StepResult::blocked(
                                step_name,
                                format!("Precondition failed: {}", precond_result.description),
                            );
                            tally.record_blocked(&fail_result, progress, &mut on_progress);
                            if let Some(ref mut state_store) = state {
                                record_step_state(
                                    step,
                                    step_name,
                                    &fail_result,
                                    state_store,
                                    project_root,
                                );
                                if !options.dry_run {
                                    persist_step_state(state_store, state_project_id, step_name);
                                }
                            }
                            slot_results[idx] = Some(fail_result);
                            scheduler.mark_done(idx);
                            continue;
                        }
                    }

                    let mut evaluator = CheckEvaluator::new(project_root, context, snapshot_store)
                        .with_step(step_name)
                        .with_step_inputs(&step.inputs)
                        .with_input_scope(&input_scope)
                        .with_search_path(recorded_results.check_search_path(step))
                        .with_command_observer(&recorded_results);
                    if let Some(wf) = workflow_name {
                        evaluator = evaluator.with_workflow(wf);
                    }
                    if let Some(check) = step
                        .execution
                        .effective_check()
                        .filter(Check::has_named_checks)
                    {
                        named_check_results.extend(collect_named_check_results(
                            step_name,
                            &check,
                            &mut evaluator,
                        ));
                    }

                    if !step_forced {
                        let decision = decide_skip(
                            &SkipInputs {
                                step,
                                step_overrides: &step_overrides,
                                interpolation: context,
                                named_check_results: &named_check_results,
                                history: Some(StepHistory {
                                    session: &recorded_results,
                                    tools: &own_tools,
                                }),
                                state: state.as_deref(),
                                interactive: false,
                            },
                            &mut evaluator,
                        );
                        if let Some(skip_result) = decision.skipped_result(step_name) {
                            on_progress(RunProgress::StepFinished {
                                name: step_name,
                                result: &skip_result,
                            });
                            if decision.computed.satisfied {
                                record_and_persist_satisfied(
                                    state.as_deref_mut(),
                                    state_project_id,
                                    step_name,
                                    decision.is_from_history(),
                                    options.dry_run,
                                );
                            }
                            progress.note(step_name, decision.visit());
                            slot_results[idx] = Some(skip_result);
                            scheduler.mark_done(idx);
                            continue;
                        }
                    }

                    match tools.provide_for_run(step, gap_checker.as_deref_mut()) {
                        ToolsWithoutAsking::Unchanged => {}
                        ToolsWithoutAsking::Activated => {
                            scheduler.push_ready(idx);
                            continue;
                        }
                        ToolsWithoutAsking::Blocked(reason) => {
                            let blocked = StepResult::blocked(step_name, reason.message());
                            tally.record_blocked(&blocked, progress, &mut on_progress);
                            slot_results[idx] = Some(blocked);
                            scheduler.mark_done(idx);
                            continue;
                        }
                    }

                    on_progress(RunProgress::StepStarting {
                        name: step_name,
                        index: idx,
                        total,
                    });

                    let recorder = (!options.dry_run)
                        .then(|| {
                            recorded_results.recorder_without_asking(
                                step,
                                context,
                                state.as_deref(),
                                gap_checker.as_deref_mut(),
                            )
                        })
                        .flatten();
                    let exec_options = ExecutionOptions {
                        force: step_forced,
                        dry_run: options.dry_run,
                        capture_output: true,
                        secret_patterns: secret_patterns.clone(),
                        run_lock_workflow: run_lock_workflow_name(workflow_name),
                        run_lock_log_path: options.log_path.clone(),
                        run_lock_override: exec_overrides.run_lock,
                        timeout_override: exec_overrides.timeout,
                        no_output_timeout_override: exec_overrides.no_output_timeout,
                        after_always: Some(step_after_always),
                        run_slots: run_slots.cloned(),
                        slot_weight_override: exec_overrides.slot_weight,
                        wait_callback: None,
                        recorder,
                        check_search_path: recorded_results.check_search_path(step),
                    };

                    let worker_tx = tx.clone();
                    let process_env = recorded_results.process_env();

                    in_flight += 1;
                    if needs_exclusive {
                        in_flight_exclusive = true;
                    }

                    scope.spawn(move || {
                        let guard = WorkerPanicGuard {
                            tx: worker_tx,
                            idx,
                            step_name: &step.name,
                            started: Instant::now(),
                            was_exclusive: needs_exclusive,
                            sent: false,
                        };
                        let outcome = execute_step(
                            step,
                            project_root,
                            context,
                            step_base_env,
                            &process_env,
                            &exec_options,
                            None,
                        );
                        guard.send(outcome);
                    });
                }

                if in_flight == 0 {
                    break;
                }

                let Ok(first_done) = rx.recv() else {
                    break;
                };
                let mut completed_batch = vec![first_done];
                while let Ok(more) = rx.try_recv() {
                    completed_batch.push(more);
                }

                for done in completed_batch {
                    in_flight -= 1;
                    if done.was_exclusive {
                        in_flight_exclusive = false;
                        scheduler.requeue_deferred();
                    }

                    if done.panicked {
                        tally.has_problem = true;
                        stop_launching = true;
                        scheduler.mark_done(done.idx);
                        continue;
                    }

                    let step_name = &plan.steps_to_run[done.idx];
                    let step = &steps_map[step_name];

                    let result = match done.outcome {
                        Ok(result) => result,
                        Err(BivvyError::RequiredStepsUnmet(refusal)) => {
                            refused.insert(done.idx, refusal);
                            scheduler.push_ready(done.idx);
                            continue;
                        }
                        Err(e @ BivvyError::RunLocked { .. })
                        | Err(e @ BivvyError::SlotUnavailable { .. }) => {
                            if fatal_error.is_none() {
                                fatal_error = Some(e);
                            }
                            stop_launching = true;
                            scheduler.mark_done(done.idx);
                            continue;
                        }
                        Err(e) => {
                            warn!("Step '{}' errored: {}", step_name, e);
                            StepResult::failure(step_name, done.elapsed, e.to_string(), None)
                        }
                    };

                    for hook_err in &result.after_hook_errors {
                        warn!("After hook failed for step '{}': {}", step_name, hook_err);
                    }

                    on_progress(RunProgress::StepFinished {
                        name: step_name,
                        result: &result,
                    });

                    if let Some(ref mut state_store) = state {
                        record_step_state(step, step_name, &result, state_store, project_root);
                        if !options.dry_run {
                            persist_step_state(state_store, state_project_id, step_name);
                        }
                    }

                    let status = result.status();
                    note_attempt(
                        recorded_results.progress(),
                        step_name,
                        status,
                        options.dry_run,
                    );

                    if status == StepStatus::Completed && !options.dry_run {
                        if let Some(ref captured) = result.captured_baselines {
                            captured.record_into(snapshot_store);
                        }
                    }

                    if status == StepStatus::Cancelled {
                        tally.has_problem = true;
                        workflow_cancelled = true;
                        stop_launching = true;
                        if let Some(lock_id) = result.cancel_lock_id.clone() {
                            cancel_lock_ids.push(lock_id);
                        }
                    } else if status == StepStatus::Failed {
                        tally.has_problem = true;
                        if !step.behavior.allow_failure {
                            tally.failed_steps.insert(step_name.clone());
                        }
                    }

                    slot_results[done.idx] = Some(result);
                    scheduler.mark_done(done.idx);
                }
            }
        });

        if let Some(err) = fatal_error {
            return Err(err);
        }

        let results: Vec<StepResult> = slot_results.into_iter().flatten().collect();
        let mut all_skipped: Vec<String> = plan.flag_skipped.into_iter().collect();
        all_skipped.extend(plan.env_skipped);

        Ok(WorkflowResult {
            workflow: run_event_workflow_name(workflow_name),
            steps: results,
            skipped: all_skipped,
            duration: start.elapsed(),
            success: !tally.has_problem,
            aborted: false,
            cancelled: workflow_cancelled,
            cancel_lock_ids,
            step_reports: Vec::new(),
            has_blocked_steps: tally.has_blocked_steps,
        })
    }
}
