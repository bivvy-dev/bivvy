//! Interactive workflow orchestration.
//!
//! This module contains the interactive execution loop (`run_with_ui`) — the
//! workflow-level coordination layer. Step-level concerns (prompts, execution,
//! recovery, error display) are delegated to [`super::step_manager::StepManager`].
//!
//! Step execution with recovery is in [`super::execution`]. Prompt conversion
//! is in [`super::execution::config_prompt_to_ui_prompt`].

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::CheckResult;
use crate::config::resolve_workflow;
use crate::config::schema::StepOverride;
use crate::error::{BivvyError, Result};
use crate::logging::{BivvyEvent, StepOutcomeKind};
use crate::state::satisfaction::SatisfactionRecord;
use crate::ui::theme::BivvyTheme;

use super::decision::effective_after_always;
use super::plan::build_execution_plan;
use super::step_manager::{
    SkipCategory, StepAction, StepExecState, StepExecutionOptions, StepManager, StepRunChannels,
    WorkflowSnapshot,
};
use super::workflow::{RunChannels, RunContext, RunInputs, WorkflowResult, WorkflowRunner};

impl<'a> WorkflowRunner<'a> {
    /// Run a workflow with full interactive UI support.
    ///
    /// This is the primary execution entry point for interactive use. It manages
    /// the workflow lifecycle: building the execution plan, iterating over steps,
    /// updating the progress bar, tracking workflow state, and recording results.
    ///
    /// Step-level concerns (check evaluation, prompts, execution, recovery) are
    /// delegated to [`StepManager`].
    pub fn run_with_ui(
        &mut self,
        ctx: &RunContext<'_>,
        inputs: RunInputs<'_>,
        channels: RunChannels<'_>,
        workflow_non_interactive: bool,
        step_overrides: &HashMap<String, StepOverride>,
    ) -> Result<WorkflowResult> {
        let RunContext {
            options,
            interpolation,
            project_root,
            base_env,
            process_env,
        } = *ctx;
        let RunInputs {
            mut gap_checker,
            state,
            satisfaction_cache,
        } = inputs;
        let RunChannels {
            ui,
            workflow_display,
            event_bus,
        } = channels;

        let start = Instant::now();
        let workflow_name = options.workflow.as_deref().unwrap_or("default");
        let mut context = interpolation.clone();

        let resolved_workflow = resolve_workflow(self.config, workflow_name)?;
        let graph = self.build_graph_from_resolved(&resolved_workflow)?;
        let workflow_steps = resolved_workflow.step_names();
        let plan = build_execution_plan(&graph, &workflow_steps, options, &self.steps)?;
        let step_base_envs = self.resolve_step_base_envs(&resolved_workflow, project_root)?;

        let mut effective_overrides = resolved_workflow.step_overrides_map();
        for (k, v) in step_overrides {
            effective_overrides.insert(k.clone(), v.clone());
        }

        let mut effective_force = options.force.clone();
        effective_force.extend(resolved_workflow.forced_steps());

        let total = plan.steps_to_run.len();
        let theme = BivvyTheme::new();

        event_bus.emit(&BivvyEvent::WorkflowStarted {
            name: workflow_name.to_string(),
            step_count: total,
        });

        for skip_name in &plan.flag_skipped {
            event_bus.emit(&BivvyEvent::StepFilteredOut {
                name: skip_name.clone(),
                reason: "skip_flag".to_string(),
            });
            event_bus.emit(&BivvyEvent::StepOutcome {
                name: skip_name.clone(),
                outcome: StepOutcomeKind::FilteredOut,
                detail: Some("skip_flag".to_string()),
                duration_ms: None,
            });
            ui.message(&format!(
                "    {}",
                theme.format_skipped(&format!("{} skipped", skip_name))
            ));
        }
        for skip_name in &plan.env_skipped {
            event_bus.emit(&BivvyEvent::StepFilteredOut {
                name: skip_name.clone(),
                reason: "environment".to_string(),
            });
            let env_label = options.active_environment.as_deref().unwrap_or("unknown");
            event_bus.emit(&BivvyEvent::StepOutcome {
                name: skip_name.clone(),
                outcome: StepOutcomeKind::FilteredOut,
                detail: Some(format!("not in {} environment", env_label)),
                duration_ms: None,
            });
            ui.message(&format!(
                "    {}",
                theme.format_skipped(&format!(
                    "{} skipped (not in {} environment)",
                    skip_name, env_label
                ))
            ));
        }

        if self.config.settings.execution.parallel {
            return self.run_with_ui_parallel(
                super::parallel_ui::ParallelUiRun {
                    ctx,
                    workflow_name,
                    resolved_workflow: &resolved_workflow,
                    plan,
                    step_base_envs: &step_base_envs,
                    workflow_non_interactive,
                    effective_overrides: &effective_overrides,
                    effective_force: &effective_force,
                    theme: &theme,
                    start,
                },
                RunInputs {
                    gap_checker,
                    state,
                    satisfaction_cache,
                },
                RunChannels {
                    ui,
                    workflow_display,
                    event_bus,
                },
            );
        }

        let mut results = Vec::new();
        let mut all_success = true;
        let mut failed_steps: HashSet<String> = HashSet::new();
        let mut user_skipped_steps: HashSet<String> = HashSet::new();
        let mut satisfied_steps: HashSet<String> = HashSet::new();
        let mut named_check_results: HashMap<String, CheckResult> = HashMap::new();
        let mut workflow_aborted = false;
        let mut workflow_cancelled = false;
        let mut cancel_lock_ids = Vec::new();

        workflow_display.start_progress(total);

        for (index, step_name) in plan.steps_to_run.iter().enumerate() {
            let step =
                &self
                    .steps
                    .get(step_name)
                    .ok_or_else(|| BivvyError::ConfigValidationError {
                        message: format!("Step '{}' not found in resolved steps", step_name),
                    })?;

            workflow_display.update_progress(index + 1, total, start.elapsed());

            let mut step_display = workflow_display.begin_step(index, total);

            let step_mgr = StepManager::new(step, step_name, index, total, &theme);

            let step_non_interactive =
                workflow_non_interactive || resolved_workflow.step_non_interactive(step_name);
            let step_interactive = ui.is_interactive() && !step_non_interactive;
            let step_base_env = step_base_envs.get(step_name).unwrap_or(base_env);
            let step_after_always = effective_after_always(
                step,
                step_name,
                &effective_overrides,
                resolved_workflow.step_after_always_default(step_name),
                self.config.settings.defaults.after_always,
            );

            let exec_opts = StepExecutionOptions {
                dry_run: options.dry_run,
                interactive: step_interactive,
                diagnostic_funnel: options.diagnostic_funnel,
                project_root,
                workflow_name,
                log_path: options.log_path.as_deref(),
                base_env: step_base_env,
                process_env,
                force_steps: &effective_force,
                force_all: options.force_all,
                provided_requirements: &options.provided_requirements,
                after_always: step_after_always,
                secret_patterns: &self.config.settings.env_vars.secret_env,
            };

            let exec_state = StepExecState {
                context: &mut context,
                step_overrides: &effective_overrides,
                gap_checker: &mut gap_checker,
                snapshot_store: &mut self.snapshot_store,
                state: state.as_deref(),
                satisfaction_cache,
                named_check_results: &mut named_check_results,
            };
            let snapshot = WorkflowSnapshot {
                steps: &self.steps,
                results: &results,
                failed_steps: &failed_steps,
                user_skipped_steps: &user_skipped_steps,
                satisfied_steps: &satisfied_steps,
            };
            let channels = StepRunChannels {
                ui,
                step_display: step_display.as_mut(),
                event_bus,
            };
            let action = step_mgr.execute(&exec_opts, exec_state, &snapshot, channels)?;

            match action {
                StepAction::Completed(result) => {
                    satisfied_steps.insert(step_name.clone());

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
                    satisfaction_cache.store(step_name, record);

                    if !options.dry_run {
                        if let Some(check) = step.execution.effective_check() {
                            let mut evaluator = CheckEvaluator::new(
                                project_root,
                                &context,
                                &mut self.snapshot_store,
                            )
                            .with_step(step_name)
                            .with_workflow(workflow_name);
                            evaluator.record_run_baselines(&check);
                        }
                    }

                    results.push(result);
                }

                StepAction::Skipped(result, category) => {
                    match category {
                        SkipCategory::Satisfied => {
                            satisfied_steps.insert(step_name.clone());
                        }
                        SkipCategory::UserDeclined | SkipCategory::DependencySkipped => {
                            user_skipped_steps.insert(step_name.clone());
                        }
                        SkipCategory::RecoverySkipped | SkipCategory::Other => {}
                    }
                    results.push(result);
                }

                StepAction::Failed(result) => {
                    all_success = false;
                    if !step.behavior.allow_failure {
                        failed_steps.insert(step_name.clone());
                    }
                    results.push(result);
                }

                StepAction::Blocked => {
                    all_success = false;
                    failed_steps.insert(step_name.clone());
                }

                StepAction::Aborted(result) => {
                    results.push(result);
                    workflow_aborted = true;
                    all_success = false;
                    break;
                }

                StepAction::Cancelled(result) => {
                    if let Some(lock_id) = result.cancel_lock_id.clone() {
                        cancel_lock_ids.push(lock_id);
                    }
                    results.push(result);
                    workflow_cancelled = true;
                    all_success = false;
                    break;
                }
            }

            workflow_display.update_progress(index + 1, total, start.elapsed());
        }

        if !options.dry_run {
            if let Err(e) = satisfaction_cache.flush() {
                tracing::warn!("Failed to flush satisfaction cache: {}", e);
            }
        }

        workflow_display.finish_progress();

        let mut all_skipped: Vec<String> = plan.flag_skipped.into_iter().collect();
        all_skipped.extend(plan.env_skipped);

        let steps_run = results.len();
        let steps_skipped_count = all_skipped.len();
        let duration = start.elapsed();

        event_bus.emit(&BivvyEvent::WorkflowCompleted {
            name: workflow_name.to_string(),
            success: all_success,
            aborted: workflow_aborted,
            cancelled: workflow_cancelled,
            steps_run,
            steps_skipped: steps_skipped_count,
            duration_ms: duration.as_millis() as u64,
        });

        Ok(WorkflowResult {
            workflow: workflow_name.to_string(),
            steps: results,
            skipped: all_skipped,
            duration,
            success: all_success,
            aborted: workflow_aborted,
            cancelled: workflow_cancelled,
            cancel_lock_ids,
        })
    }
}
