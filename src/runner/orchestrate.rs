//! Interactive workflow orchestration.
//!
//! This module contains the interactive execution loop (`run_with_ui`) — the
//! workflow-level coordination layer. Step-level concerns (prompts, execution,
//! recovery, error display) are delegated to [`super::step_manager::StepManager`].
//!
//! Step execution with recovery is in [`super::execution`]. Prompt conversion
//! is in [`super::execution::config_prompt_to_ui_prompt`].

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use crate::checks::CheckResult;
use crate::config::interpolation::{resolve_string, InterpolationContext};
use crate::config::schema::StepOverride;
use crate::error::{BivvyError, Result};
use crate::logging::{BivvyEvent, StepOutcomeKind};
use crate::state::satisfaction::SatisfactionRecord;
use crate::steps::{ResolvedStep, StepResult};
use crate::ui::theme::BivvyTheme;

use super::decision::{
    effective_after_always, effective_recorded_result_reuse, effective_requires_passed,
};
use super::json_report::{
    build_json_secret_masker, format_utc_millis, BlockReasonKind, PlannedAction, StepJsonStatus,
    StepOutputJson, StepRunDecision, StepRunReport, SENSITIVE_COMMAND_PLACEHOLDER,
};
use super::plan::build_execution_plan;
use super::run_slots::RunSlotsPolicy;
use super::step_manager::{
    SkipCategory, StepAction, StepExecState, StepExecutionOptions, StepManager, StepRunChannels,
    WorkflowSnapshot,
};
use super::tree_cache::{
    evaluate_required_steps_gate, evaluate_step_tree_outcome, record_step_tree_outcome,
    RequiredStepsEvalContext, TreeRunSession,
};
use super::workflow::{
    record_and_persist_step_result, run_event_workflow_name, RunChannels, RunContext, RunInputs,
    WorkflowResult, WorkflowRunner,
};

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
            mut state,
            satisfaction_cache,
        } = inputs;
        let RunChannels {
            ui,
            workflow_display,
            event_bus,
        } = channels;

        let start = Instant::now();
        let (workflow_name, resolved_workflow) = self.resolve_target(options)?;
        let restrict_deps = workflow_name.is_none();
        let mut context = interpolation.clone();

        let mut effective_overrides = resolved_workflow.step_overrides_map();
        for (k, v) in step_overrides {
            effective_overrides.insert(k.clone(), v.clone());
        }
        let graph = self.build_graph_from_resolved_with_overrides(
            &resolved_workflow,
            &effective_overrides,
            restrict_deps,
        )?;
        let workflow_steps = resolved_workflow.step_names();
        let topo_order = graph.topological_order_stable(&workflow_steps)?;
        let plan = build_execution_plan(&graph, &workflow_steps, options, &self.steps)?;
        let step_base_envs = self.resolve_step_base_envs(&resolved_workflow, project_root)?;

        let mut effective_force = options.force.clone();
        effective_force.extend(resolved_workflow.forced_steps());

        let total = plan.steps_to_run.len();
        let theme = BivvyTheme::new();
        let secret_patterns = &self.config.settings.env_vars.secret_env;
        let run_slots_policy = RunSlotsPolicy::from_settings(
            &self.config.settings.run_slots,
            self.config.settings.defaults.slot_weight,
            project_root,
        )?;
        let mut reports_by_name: HashMap<String, StepRunReport> = HashMap::new();

        event_bus.emit(&BivvyEvent::WorkflowStarted {
            name: run_event_workflow_name(workflow_name),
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
            if let Some(step) = self.steps.get(skip_name) {
                let is_explicit = options.skip.contains(skip_name);
                let (planned_action, skip_reason, decision_reason) = if is_explicit {
                    (
                        PlannedAction::SkipExplicit,
                        "skip_flag",
                        "Skipped by --skip flag".to_string(),
                    )
                } else {
                    (
                        PlannedAction::SkipDependency,
                        "dependency_skipped",
                        "Skipped because a dependency was skipped".to_string(),
                    )
                };
                let step_base_env = step_base_envs.get(skip_name).unwrap_or(base_env);
                reports_by_name.insert(
                    skip_name.clone(),
                    build_filtered_report(
                        step,
                        project_root,
                        &effective_overrides,
                        planned_action,
                        skip_reason,
                        decision_reason,
                        &context,
                        step_base_env,
                        process_env,
                        secret_patterns,
                    ),
                );
            }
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
            if let Some(step) = self.steps.get(skip_name) {
                let step_base_env = step_base_envs.get(skip_name).unwrap_or(base_env);
                reports_by_name.insert(
                    skip_name.clone(),
                    build_filtered_report(
                        step,
                        project_root,
                        &effective_overrides,
                        PlannedAction::SkipEnvironment,
                        "environment",
                        format!("Not in {} environment", env_label),
                        &context,
                        step_base_env,
                        process_env,
                        secret_patterns,
                    ),
                );
            }
        }

        self.ensure_tree_result_store(project_root);

        if self.config.settings.execution.parallel {
            return self.run_with_ui_parallel(
                super::parallel_ui::ParallelUiRun {
                    ctx,
                    workflow_name,
                    resolved_workflow: &resolved_workflow,
                    plan,
                    ordered_names: topo_order,
                    reports_by_name,
                    step_base_envs: &step_base_envs,
                    workflow_non_interactive,
                    effective_overrides: &effective_overrides,
                    effective_force: &effective_force,
                    theme: &theme,
                    start,
                    run_slots: run_slots_policy.as_ref(),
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

        let tree_session = TreeRunSession::try_new(
            &self.config.settings.state,
            project_root,
            workflow_name,
            options.active_environment.as_deref(),
        );

        let mut results = Vec::new();
        let mut all_success = true;
        let mut has_blocked_steps = false;
        let mut failed_steps: HashSet<String> = HashSet::new();
        let mut blocked_steps: HashSet<String> = HashSet::new();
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

            let step_requires_passed =
                effective_requires_passed(step, step_name, &effective_overrides);
            let required_steps_gate = evaluate_required_steps_gate(
                &step_requires_passed,
                &RequiredStepsEvalContext {
                    state_settings: &self.config.settings.state,
                    tree_session: tree_session.as_ref(),
                    all_steps: &self.steps,
                    step_overrides: &effective_overrides,
                    interpolation: &context,
                    step_base_envs: &step_base_envs,
                    base_env,
                    process_env,
                },
                &mut self.tree_result_store,
            );
            let step_reuse_recorded = effective_recorded_result_reuse(
                step,
                step_name,
                &effective_overrides,
                self.config.settings.defaults.reuse_recorded_result,
                self.config.settings.state.is_tree_mode(),
                options.fresh,
            );
            let prepared_tree = tree_session.as_ref().and_then(|session| {
                session.prepare_step(
                    step,
                    &effective_overrides,
                    &context,
                    step_base_env,
                    process_env,
                )
            });
            let tree_outcome = evaluate_step_tree_outcome(
                tree_session.as_ref(),
                &mut self.tree_result_store,
                prepared_tree.as_ref(),
                options.dry_run,
                step_reuse_recorded,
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
                secret_patterns,
                run_slots: run_slots_policy.as_ref(),
                tree_outcome: tree_outcome.as_ref(),
                required_steps_gate: required_steps_gate.as_ref(),
                capture_tree_baseline_branch: tree_session
                    .as_ref()
                    .map(|session| session.baseline_branch()),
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
                blocked_steps: &blocked_steps,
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
                        if let Some(ref captured) = result.captured_baselines {
                            captured.record_into(&mut self.snapshot_store);
                        }
                    }

                    record_step_tree_outcome(
                        tree_session.as_ref(),
                        &mut self.tree_result_store,
                        prepared_tree.as_ref(),
                        &result,
                        options.dry_run,
                    );

                    record_and_persist_step_result(
                        state.as_deref_mut(),
                        self.state_project_id.as_ref(),
                        &result,
                        options.dry_run,
                    );

                    reports_by_name.insert(
                        step_name.clone(),
                        build_completed_report(
                            step,
                            project_root,
                            &result,
                            &effective_overrides,
                            options.dry_run,
                            &context,
                            step_base_env,
                            process_env,
                            secret_patterns,
                        ),
                    );
                    results.push(result);
                }

                StepAction::Skipped(result, category) => {
                    match category {
                        SkipCategory::Satisfied => {
                            satisfied_steps.insert(step_name.clone());
                            record_and_persist_step_result(
                                state.as_deref_mut(),
                                self.state_project_id.as_ref(),
                                &result,
                                options.dry_run,
                            );
                            reports_by_name.insert(
                                step_name.clone(),
                                build_skipped_report(
                                    step,
                                    project_root,
                                    &result,
                                    category,
                                    &effective_overrides,
                                    &context,
                                    step_base_env,
                                    process_env,
                                    secret_patterns,
                                ),
                            );
                        }
                        SkipCategory::RequirementNotMet => {
                            all_success = false;
                            has_blocked_steps = true;
                            blocked_steps.insert(step_name.clone());
                            let message = result
                                .check_result
                                .as_ref()
                                .map(|c| c.description.clone())
                                .unwrap_or_else(|| "Blocked (requirement not met)".to_string());
                            reports_by_name.insert(
                                step_name.clone(),
                                build_blocked_report(
                                    step,
                                    project_root,
                                    &effective_overrides,
                                    BlockReasonKind::RequirementNotMet,
                                    message,
                                    &context,
                                    step_base_env,
                                    process_env,
                                    secret_patterns,
                                ),
                            );
                        }
                        SkipCategory::UserDeclined | SkipCategory::DependencySkipped => {
                            user_skipped_steps.insert(step_name.clone());
                            reports_by_name.insert(
                                step_name.clone(),
                                build_skipped_report(
                                    step,
                                    project_root,
                                    &result,
                                    category,
                                    &effective_overrides,
                                    &context,
                                    step_base_env,
                                    process_env,
                                    secret_patterns,
                                ),
                            );
                        }
                        SkipCategory::RecoverySkipped | SkipCategory::Other => {
                            if category == SkipCategory::RecoverySkipped {
                                record_step_tree_outcome(
                                    tree_session.as_ref(),
                                    &mut self.tree_result_store,
                                    prepared_tree.as_ref(),
                                    &result,
                                    options.dry_run,
                                );
                                record_and_persist_step_result(
                                    state.as_deref_mut(),
                                    self.state_project_id.as_ref(),
                                    &result,
                                    options.dry_run,
                                );
                            }
                            reports_by_name.insert(
                                step_name.clone(),
                                build_skipped_report(
                                    step,
                                    project_root,
                                    &result,
                                    category,
                                    &effective_overrides,
                                    &context,
                                    step_base_env,
                                    process_env,
                                    secret_patterns,
                                ),
                            );
                        }
                    }
                    results.push(result);
                }

                StepAction::Failed(result) => {
                    record_step_tree_outcome(
                        tree_session.as_ref(),
                        &mut self.tree_result_store,
                        prepared_tree.as_ref(),
                        &result,
                        options.dry_run,
                    );
                    record_and_persist_step_result(
                        state.as_deref_mut(),
                        self.state_project_id.as_ref(),
                        &result,
                        options.dry_run,
                    );
                    all_success = false;
                    if !step.behavior.allow_failure {
                        failed_steps.insert(step_name.clone());
                    }
                    reports_by_name.insert(
                        step_name.clone(),
                        build_failed_report(
                            step,
                            project_root,
                            &result,
                            &effective_overrides,
                            &context,
                            step_base_env,
                            process_env,
                            secret_patterns,
                        ),
                    );
                    results.push(result);
                }

                StepAction::Blocked {
                    reason_kind,
                    message,
                } => {
                    all_success = false;
                    has_blocked_steps = true;
                    blocked_steps.insert(step_name.clone());
                    reports_by_name.insert(
                        step_name.clone(),
                        build_blocked_report(
                            step,
                            project_root,
                            &effective_overrides,
                            reason_kind,
                            message,
                            &context,
                            step_base_env,
                            process_env,
                            secret_patterns,
                        ),
                    );
                }

                StepAction::RunLocked { message } => {
                    all_success = false;
                    has_blocked_steps = true;
                    blocked_steps.insert(step_name.clone());
                    reports_by_name.insert(
                        step_name.clone(),
                        build_blocked_report(
                            step,
                            project_root,
                            &effective_overrides,
                            BlockReasonKind::RunLocked,
                            message,
                            &context,
                            step_base_env,
                            process_env,
                            secret_patterns,
                        ),
                    );
                    record_remaining_pending(
                        &plan.steps_to_run[index + 1..],
                        &self.steps,
                        project_root,
                        &effective_overrides,
                        &context,
                        &step_base_envs,
                        base_env,
                        process_env,
                        secret_patterns,
                        &mut reports_by_name,
                    );
                    break;
                }

                StepAction::Aborted(result) => {
                    record_step_tree_outcome(
                        tree_session.as_ref(),
                        &mut self.tree_result_store,
                        prepared_tree.as_ref(),
                        &result,
                        options.dry_run,
                    );
                    record_and_persist_step_result(
                        state.as_deref_mut(),
                        self.state_project_id.as_ref(),
                        &result,
                        options.dry_run,
                    );
                    reports_by_name.insert(
                        step_name.clone(),
                        build_failed_report(
                            step,
                            project_root,
                            &result,
                            &effective_overrides,
                            &context,
                            step_base_env,
                            process_env,
                            secret_patterns,
                        ),
                    );
                    results.push(result);
                    workflow_aborted = true;
                    all_success = false;
                    record_remaining_pending(
                        &plan.steps_to_run[index + 1..],
                        &self.steps,
                        project_root,
                        &effective_overrides,
                        &context,
                        &step_base_envs,
                        base_env,
                        process_env,
                        secret_patterns,
                        &mut reports_by_name,
                    );
                    break;
                }

                StepAction::Cancelled(result) => {
                    if let Some(lock_id) = result.cancel_lock_id.clone() {
                        cancel_lock_ids.push(lock_id);
                    }
                    record_and_persist_step_result(
                        state.as_deref_mut(),
                        self.state_project_id.as_ref(),
                        &result,
                        options.dry_run,
                    );
                    reports_by_name.insert(
                        step_name.clone(),
                        build_cancelled_report(
                            step,
                            project_root,
                            &result,
                            &effective_overrides,
                            &context,
                            step_base_env,
                            process_env,
                            secret_patterns,
                        ),
                    );
                    results.push(result);
                    workflow_cancelled = true;
                    all_success = false;
                    record_remaining_pending(
                        &plan.steps_to_run[index + 1..],
                        &self.steps,
                        project_root,
                        &effective_overrides,
                        &context,
                        &step_base_envs,
                        base_env,
                        process_env,
                        secret_patterns,
                        &mut reports_by_name,
                    );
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

        let step_reports: Vec<StepRunReport> = topo_order
            .iter()
            .filter_map(|name| reports_by_name.remove(name))
            .collect();

        event_bus.emit(&BivvyEvent::WorkflowCompleted {
            name: run_event_workflow_name(workflow_name),
            success: all_success,
            aborted: workflow_aborted,
            cancelled: workflow_cancelled,
            steps_run,
            steps_skipped: steps_skipped_count,
            duration_ms: duration.as_millis() as u64,
        });

        Ok(WorkflowResult {
            workflow: run_event_workflow_name(workflow_name),
            steps: results,
            skipped: all_skipped,
            duration,
            success: all_success,
            aborted: workflow_aborted,
            cancelled: workflow_cancelled,
            cancel_lock_ids,
            step_reports,
            has_blocked_steps,
        })
    }
}

fn effective_timeout_secs(
    step: &ResolvedStep,
    step_overrides: &HashMap<String, StepOverride>,
) -> Option<u64> {
    let duration = step_overrides
        .get(&step.name)
        .and_then(|o| o.timeout.as_ref())
        .map(|tv| crate::steps::resolved::resolve_timeout(Some(tv)))
        .unwrap_or(step.execution.timeout);
    duration.map(|d| d.as_secs())
}

fn resolve_safe_command(
    step: &ResolvedStep,
    project_root: &Path,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
) -> String {
    if step.behavior.sensitive {
        return SENSITIVE_COMMAND_PLACEHOLDER.to_string();
    }
    let env =
        crate::steps::executor::build_step_env_lenient(step, project_root, base_env, process_env);
    let mut ctx = context.with_step_inputs(&step.inputs);
    ctx.env = env.clone();
    let raw = resolve_string(&step.execution.command, &ctx)
        .unwrap_or_else(|_| step.execution.command.clone());
    let masker = build_json_secret_masker(&env, secret_patterns);
    masker.mask(&raw)
}

fn mask_step_error(
    step: &ResolvedStep,
    project_root: &Path,
    error: Option<&str>,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
) -> Option<String> {
    let raw_error = error?;
    let env =
        crate::steps::executor::build_step_env_lenient(step, project_root, base_env, process_env);
    let masker = build_json_secret_masker(&env, secret_patterns);
    let mut sanitized = masker.mask(raw_error);
    if step.behavior.sensitive {
        let mut ctx = context.with_step_inputs(&step.inputs);
        ctx.env = env;
        if let Ok(resolved) = resolve_string(&step.execution.command, &ctx) {
            if !resolved.is_empty() {
                let masked_resolved = masker.mask(&resolved);
                if !masked_resolved.is_empty() {
                    sanitized = sanitized.replace(&masked_resolved, SENSITIVE_COMMAND_PLACEHOLDER);
                }
                sanitized = sanitized.replace(&resolved, SENSITIVE_COMMAND_PLACEHOLDER);
            }
        }
        if !step.execution.command.is_empty() {
            let masked_raw = masker.mask(&step.execution.command);
            if !masked_raw.is_empty() {
                sanitized = sanitized.replace(&masked_raw, SENSITIVE_COMMAND_PLACEHOLDER);
            }
            sanitized = sanitized.replace(&step.execution.command, SENSITIVE_COMMAND_PLACEHOLDER);
        }
    }
    Some(sanitized)
}

fn step_output_from_result(step: &ResolvedStep, result: &StepResult) -> Option<StepOutputJson> {
    if step.behavior.sensitive {
        return None;
    }
    if result.stdout.is_some() || result.stderr.is_some() {
        return Some(StepOutputJson {
            stdout: result.stdout.clone().unwrap_or_default(),
            stderr: result.stderr.clone().unwrap_or_default(),
        });
    }
    result.output.as_ref().map(|text| {
        if result.success {
            StepOutputJson {
                stdout: text.clone(),
                stderr: String::new(),
            }
        } else {
            StepOutputJson {
                stdout: String::new(),
                stderr: text.clone(),
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_completed_report(
    step: &ResolvedStep,
    project_root: &Path,
    result: &StepResult,
    step_overrides: &HashMap<String, StepOverride>,
    dry_run: bool,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
) -> StepRunReport {
    let command = result.resolved_command.clone().unwrap_or_else(|| {
        resolve_safe_command(
            step,
            project_root,
            context,
            base_env,
            process_env,
            secret_patterns,
        )
    });
    if dry_run {
        return StepRunReport {
            name: step.name.clone(),
            title: step.title.clone(),
            status: StepJsonStatus::Pending,
            decision: StepRunDecision::DryRun,
            ran: false,
            decision_reason: Some("Dry run".to_string()),
            planned_action: PlannedAction::Run,
            skip_reason: None,
            block_reason: None,
            started_at: None,
            duration_ms: 0,
            exit_code: None,
            attempts: 0,
            command,
            timeout: effective_timeout_secs(step, step_overrides),
            depends_on: step.depends_on.clone(),
            output: None,
        };
    }

    StepRunReport {
        name: step.name.clone(),
        title: step.title.clone(),
        status: StepJsonStatus::Completed,
        decision: StepRunDecision::Passed,
        ran: true,
        decision_reason: result.recovery_detail.clone(),
        planned_action: PlannedAction::Run,
        skip_reason: None,
        block_reason: None,
        started_at: result.started_at.map(format_utc_millis),
        duration_ms: result.duration.as_millis() as u64,
        exit_code: result.exit_code,
        attempts: result.attempts.max(1),
        command,
        timeout: effective_timeout_secs(step, step_overrides),
        depends_on: step.depends_on.clone(),
        output: step_output_from_result(step, result),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_skipped_report(
    step: &ResolvedStep,
    project_root: &Path,
    result: &StepResult,
    category: SkipCategory,
    step_overrides: &HashMap<String, StepOverride>,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
) -> StepRunReport {
    let command = resolve_safe_command(
        step,
        project_root,
        context,
        base_env,
        process_env,
        secret_patterns,
    );
    let detail = result
        .check_result
        .as_ref()
        .map(|c| c.description.clone())
        .or_else(|| result.recovery_detail.clone());

    let (decision, planned_action, skip_reason) = match category {
        SkipCategory::Satisfied => (
            StepRunDecision::ReusedRecordedResult,
            PlannedAction::SkipCompleted,
            Some("completed".to_string()),
        ),
        SkipCategory::DependencySkipped => (
            StepRunDecision::Skipped,
            PlannedAction::SkipDependency,
            Some("dependency_skipped".to_string()),
        ),
        SkipCategory::UserDeclined => (
            StepRunDecision::Skipped,
            PlannedAction::Run,
            Some("user_declined".to_string()),
        ),
        SkipCategory::RecoverySkipped => (
            StepRunDecision::Skipped,
            PlannedAction::Run,
            Some("recovery_skipped".to_string()),
        ),
        SkipCategory::RequirementNotMet | SkipCategory::Other => (
            StepRunDecision::Skipped,
            PlannedAction::Run,
            Some("skipped".to_string()),
        ),
    };

    StepRunReport {
        name: step.name.clone(),
        title: step.title.clone(),
        status: StepJsonStatus::Skipped,
        decision,
        ran: false,
        decision_reason: detail,
        planned_action,
        skip_reason,
        block_reason: None,
        started_at: None,
        duration_ms: 0,
        exit_code: None,
        attempts: 0,
        command,
        timeout: effective_timeout_secs(step, step_overrides),
        depends_on: step.depends_on.clone(),
        output: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_failed_report(
    step: &ResolvedStep,
    project_root: &Path,
    result: &StepResult,
    step_overrides: &HashMap<String, StepOverride>,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
) -> StepRunReport {
    let command = result.resolved_command.clone().unwrap_or_else(|| {
        resolve_safe_command(
            step,
            project_root,
            context,
            base_env,
            process_env,
            secret_patterns,
        )
    });
    let status = if result.termination_reason.is_some() {
        StepJsonStatus::TimedOut
    } else {
        StepJsonStatus::Failed
    };
    let decision_reason = mask_step_error(
        step,
        project_root,
        result.error.as_deref(),
        context,
        base_env,
        process_env,
        secret_patterns,
    );

    StepRunReport {
        name: step.name.clone(),
        title: step.title.clone(),
        status,
        decision: StepRunDecision::Failed,
        ran: true,
        decision_reason,
        planned_action: PlannedAction::Run,
        skip_reason: None,
        block_reason: None,
        started_at: result.started_at.map(format_utc_millis),
        duration_ms: result.duration.as_millis() as u64,
        exit_code: result.exit_code,
        attempts: result.attempts.max(1),
        command,
        timeout: effective_timeout_secs(step, step_overrides),
        depends_on: step.depends_on.clone(),
        output: step_output_from_result(step, result),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_cancelled_report(
    step: &ResolvedStep,
    project_root: &Path,
    result: &StepResult,
    step_overrides: &HashMap<String, StepOverride>,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
) -> StepRunReport {
    let command = result.resolved_command.clone().unwrap_or_else(|| {
        resolve_safe_command(
            step,
            project_root,
            context,
            base_env,
            process_env,
            secret_patterns,
        )
    });

    StepRunReport {
        name: step.name.clone(),
        title: step.title.clone(),
        status: StepJsonStatus::Cancelled,
        decision: StepRunDecision::Cancelled,
        ran: true,
        decision_reason: result
            .recovery_detail
            .clone()
            .or_else(|| Some("Cancelled".to_string())),
        planned_action: PlannedAction::Run,
        skip_reason: None,
        block_reason: None,
        started_at: result.started_at.map(format_utc_millis),
        duration_ms: result.duration.as_millis() as u64,
        exit_code: result.exit_code,
        attempts: result.attempts.max(1),
        command,
        timeout: effective_timeout_secs(step, step_overrides),
        depends_on: step.depends_on.clone(),
        output: step_output_from_result(step, result),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_blocked_report(
    step: &ResolvedStep,
    project_root: &Path,
    step_overrides: &HashMap<String, StepOverride>,
    reason_kind: BlockReasonKind,
    message: String,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
) -> StepRunReport {
    let command = resolve_safe_command(
        step,
        project_root,
        context,
        base_env,
        process_env,
        secret_patterns,
    );
    StepRunReport {
        name: step.name.clone(),
        title: step.title.clone(),
        status: StepJsonStatus::Blocked,
        decision: StepRunDecision::Blocked,
        ran: false,
        decision_reason: Some(message),
        planned_action: PlannedAction::Block,
        skip_reason: None,
        block_reason: Some(reason_kind),
        started_at: None,
        duration_ms: 0,
        exit_code: None,
        attempts: 0,
        command,
        timeout: effective_timeout_secs(step, step_overrides),
        depends_on: step.depends_on.clone(),
        output: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_filtered_report(
    step: &ResolvedStep,
    project_root: &Path,
    step_overrides: &HashMap<String, StepOverride>,
    planned_action: PlannedAction,
    skip_reason: &str,
    decision_reason: String,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
) -> StepRunReport {
    let command = resolve_safe_command(
        step,
        project_root,
        context,
        base_env,
        process_env,
        secret_patterns,
    );
    StepRunReport {
        name: step.name.clone(),
        title: step.title.clone(),
        status: StepJsonStatus::Skipped,
        decision: StepRunDecision::Skipped,
        ran: false,
        decision_reason: Some(decision_reason),
        planned_action,
        skip_reason: Some(skip_reason.to_string()),
        block_reason: None,
        started_at: None,
        duration_ms: 0,
        exit_code: None,
        attempts: 0,
        command,
        timeout: effective_timeout_secs(step, step_overrides),
        depends_on: step.depends_on.clone(),
        output: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn record_remaining_pending(
    remaining: &[String],
    steps: &HashMap<String, ResolvedStep>,
    project_root: &Path,
    step_overrides: &HashMap<String, StepOverride>,
    context: &InterpolationContext,
    step_base_envs: &HashMap<String, HashMap<String, String>>,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
    reports_by_name: &mut HashMap<String, StepRunReport>,
) {
    for name in remaining {
        if reports_by_name.contains_key(name) {
            continue;
        }
        if let Some(step) = steps.get(name) {
            let step_base_env = step_base_envs.get(name).unwrap_or(base_env);
            let command = resolve_safe_command(
                step,
                project_root,
                context,
                step_base_env,
                process_env,
                secret_patterns,
            );
            reports_by_name.insert(
                name.clone(),
                StepRunReport {
                    name: step.name.clone(),
                    title: step.title.clone(),
                    status: StepJsonStatus::Pending,
                    decision: StepRunDecision::Skipped,
                    ran: false,
                    decision_reason: Some("Not reached because run stopped early".to_string()),
                    planned_action: PlannedAction::Run,
                    skip_reason: Some("not_reached".to_string()),
                    block_reason: None,
                    started_at: None,
                    duration_ms: 0,
                    exit_code: None,
                    attempts: 0,
                    command,
                    timeout: effective_timeout_secs(step, step_overrides),
                    depends_on: step.depends_on.clone(),
                    output: None,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steps::{
        ResolvedBehavior, ResolvedEnvironmentVars, ResolvedExecution, ResolvedHooks,
        ResolvedOutput, ResolvedScoping,
    };

    fn make_resolved_step(name: &str, command: &str, sensitive: bool) -> ResolvedStep {
        ResolvedStep {
            name: name.to_string(),
            title: name.to_string(),
            description: None,
            depends_on: Vec::new(),
            requires: Vec::new(),
            inputs: HashMap::new(),
            satisfied_when: Vec::new(),
            execution: ResolvedExecution {
                command: command.to_string(),
                ..Default::default()
            },
            env_vars: ResolvedEnvironmentVars::default(),
            behavior: ResolvedBehavior {
                sensitive,
                ..Default::default()
            },
            hooks: ResolvedHooks::default(),
            output: ResolvedOutput::default(),
            scoping: ResolvedScoping::default(),
        }
    }

    #[test]
    fn mask_step_error_redacts_sensitive_commands_and_env_file_secrets() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(
            temp.path().join(".env.unit"),
            "FILE_API_SECRET=unit-env-secret\n",
        )
        .unwrap();

        let mut step = make_resolved_step(
            "secret_op",
            "sensitive-tool --env ${TARGET_ENV} --key ${FILE_API_SECRET}",
            true,
        );
        step.env_vars.env_file = Some(std::path::PathBuf::from(".env.unit"));

        let mut base_env = HashMap::new();
        base_env.insert("TARGET_ENV".to_string(), "staging".to_string());
        let ctx = InterpolationContext::new();

        let err_with_resolved =
            "Command failed: sensitive-tool --env staging --key unit-env-secret (raw: sensitive-tool --env ${TARGET_ENV} --key ${FILE_API_SECRET})";
        let masked = mask_step_error(
            &step,
            temp.path(),
            Some(err_with_resolved),
            &ctx,
            &base_env,
            &HashMap::new(),
            &[],
        )
        .unwrap();

        assert!(masked.contains(SENSITIVE_COMMAND_PLACEHOLDER));
        assert!(!masked.contains("sensitive-tool"));
        assert!(!masked.contains("unit-env-secret"));
        assert!(!masked.contains("${TARGET_ENV}"));
    }

    #[test]
    fn mask_step_error_handles_none_and_masks_non_sensitive_secrets() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut step = make_resolved_step("deploy", "deploy-tool --token ${API_TOKEN}", false);
        step.env_vars
            .env
            .insert("API_TOKEN".to_string(), "unit-plain-secret".to_string());

        let ctx = InterpolationContext::new();
        assert!(mask_step_error(
            &step,
            temp.path(),
            None,
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &[],
        )
        .is_none());

        let masked = mask_step_error(
            &step,
            temp.path(),
            Some("Command failed: deploy-tool --token unit-plain-secret"),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &[],
        )
        .unwrap();

        assert!(masked.contains("deploy-tool --token ***"));
        assert!(!masked.contains("unit-plain-secret"));
        assert!(!masked.contains(SENSITIVE_COMMAND_PLACEHOLDER));
    }
}
