//! Workflow execution orchestration.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::CheckResult;
use crate::config::interpolation::InterpolationContext;
use crate::config::{
    build_yaml_env_stack_for_chain, resolve_step_list, resolve_workflow, BivvyConfig,
    ResolvedWorkflow,
};
use crate::error::{BivvyError, Result};
use crate::logging::EventBus;
use crate::requirements::checker::GapChecker;
use crate::snapshots::SnapshotStore;
use crate::state::satisfaction::SatisfactionCache;
use crate::state::{ProjectId, StateStore, TreeResultStore};
use crate::steps::{execute_step, ExecutionOptions, ResolvedStep, StepResult, StepStatus};

use super::decision;
use super::dependency::{DependencyGraph, SkipBehavior};
use super::json_report::{StepRunDecision, StepRunReport};
use super::plan::build_execution_plan;
use super::run_slots::RunSlotsPolicy;
use super::tree_cache::{
    evaluate_required_steps_gate, evaluate_step_tree_outcome, record_step_tree_outcome,
    RequiredStepsEvalContext, TreeRunSession,
};

/// Progress events emitted during workflow execution.
#[derive(Debug)]
pub enum RunProgress<'a> {
    /// A step is about to start.
    StepStarting {
        name: &'a str,
        index: usize,
        total: usize,
    },
    /// A step finished.
    StepFinished {
        name: &'a str,
        result: &'a StepResult,
    },
    /// A step was skipped.
    StepSkipped { name: &'a str },
}

/// Immutable inputs that describe how a workflow should be executed.
///
/// Bundles the run options, interpolation context, project root, and the
/// pre-merged env stacks. Callers construct this once per `bivvy run`.
pub struct RunContext<'a> {
    /// CLI/config-derived run options (workflow name, skip/force lists, dry-run, etc.).
    pub options: &'a RunOptions,
    /// Pre-evaluated variable values for `${...}` interpolation.
    pub interpolation: &'a InterpolationContext,
    /// Root of the project being run against.
    pub project_root: &'a Path,
    /// YAML-derived env stack (settings + workflow), pre-merged in priority order.
    pub base_env: &'a HashMap<String, String>,
    /// Parent process environment, which wins over `base_env` and step-level env.
    pub process_env: &'a HashMap<String, String>,
}

/// Mutable inputs threaded through the interactive run.
pub struct RunInputs<'a> {
    /// Optional requirement-gap checker (None when gap checks are disabled).
    pub gap_checker: Option<&'a mut GapChecker<'a>>,
    /// Optional state store for recording last-run timestamps.
    pub state: Option<&'a mut StateStore>,
    /// Cache of step-satisfaction records (loaded from disk, updated in-flight).
    pub satisfaction_cache: &'a mut SatisfactionCache,
}

/// UI channels available to the interactive run.
pub struct RunChannels<'a> {
    pub ui: &'a mut dyn crate::ui::UserInterface,
    pub workflow_display: &'a mut dyn super::display::WorkflowDisplay,
    pub event_bus: &'a mut EventBus,
}

/// Orchestrates the execution of a workflow.
pub struct WorkflowRunner<'a> {
    pub(super) config: &'a BivvyConfig,
    pub(super) steps: HashMap<String, ResolvedStep>,
    pub(super) snapshot_store: SnapshotStore,
    pub(super) tree_result_store: Option<TreeResultStore>,
    pub(super) state_project_id: Option<ProjectId>,
}

/// Result of running a workflow.
#[derive(Debug)]
pub struct WorkflowResult {
    /// Workflow name.
    pub workflow: String,
    /// Results from each executed step.
    pub steps: Vec<StepResult>,
    /// Names of skipped steps.
    pub skipped: Vec<String>,
    /// Total duration.
    pub duration: Duration,
    /// Whether all steps succeeded.
    pub success: bool,
    /// Whether the workflow was aborted by the user during recovery.
    pub aborted: bool,
    /// Whether the workflow was cancelled while a step was running.
    pub cancelled: bool,
    /// Lock IDs from cancelled steps awaiting acknowledgement after state flush.
    pub cancel_lock_ids: Vec<String>,
    /// Complete per-step execution and decision reports in plan order.
    pub step_reports: Vec<StepRunReport>,
    /// Whether one or more steps were blocked before executing.
    pub has_blocked_steps: bool,
}

impl WorkflowResult {
    /// Return whether at least one step executed and failed.
    pub fn has_failed_steps(&self) -> bool {
        self.steps
            .iter()
            .any(|s| !s.success && !s.skipped && !s.cancelled)
            || self
                .step_reports
                .iter()
                .any(|r| r.decision == StepRunDecision::Failed)
    }

    /// Return whether at least one step was blocked before executing.
    pub fn has_blocked_steps(&self) -> bool {
        self.has_blocked_steps
            || self
                .step_reports
                .iter()
                .any(|r| r.decision == StepRunDecision::Blocked)
    }
}

/// Options for running a workflow.
#[derive(Debug, Default)]
pub struct RunOptions {
    /// Workflow name (defaults to "default").
    pub workflow: Option<String>,
    /// Explicit step names to run directly without a workflow (`--step` / `-s`).
    pub steps: Vec<String>,
    /// Only run these steps.
    pub only: HashSet<String>,
    /// Skip these steps.
    pub skip: HashSet<String>,
    /// How to handle skipped step dependencies.
    pub skip_behavior: SkipBehavior,
    /// Force re-run these steps even if complete.
    pub force: HashSet<String>,
    /// Force re-run every step in the workflow, bypassing all checks.
    pub force_all: bool,
    /// Dry run mode.
    pub dry_run: bool,
    /// Requirements that are provided by the environment and should skip gap checks.
    pub provided_requirements: HashSet<String>,
    /// Active environment name for only_environments filtering.
    pub active_environment: Option<String>,
    /// Use the diagnostic funnel pipeline for error recovery.
    pub diagnostic_funnel: bool,
    /// Discard all persisted satisfaction records and evaluate everything fresh.
    pub fresh: bool,
    /// Active JSONL session log path, if structured logging is enabled.
    pub log_path: Option<std::path::PathBuf>,
}

impl RunOptions {
    /// Whether the named step should be forced to run, bypassing checks.
    ///
    /// A step is forced if `force_all` is set, or if its name appears in the
    /// `force` set. Step- and workflow-level force directives are merged into
    /// these fields by the caller before the runner is invoked.
    pub fn should_force(&self, step_name: &str) -> bool {
        self.force_all || self.force.contains(step_name)
    }
}

impl<'a> WorkflowRunner<'a> {
    /// Create a new workflow runner with an in-memory snapshot store.
    pub fn new(config: &'a BivvyConfig, steps: HashMap<String, ResolvedStep>) -> Self {
        Self {
            config,
            steps,
            snapshot_store: SnapshotStore::empty(),
            tree_result_store: None,
            state_project_id: None,
        }
    }

    /// Create a new workflow runner with a specific snapshot store.
    pub fn with_snapshot_store(
        config: &'a BivvyConfig,
        steps: HashMap<String, ResolvedStep>,
        snapshot_store: SnapshotStore,
    ) -> Self {
        Self {
            config,
            steps,
            snapshot_store,
            tree_result_store: None,
            state_project_id: None,
        }
    }

    /// Attach a shared repo-scoped tree result store for `settings.state.mode: tree`.
    pub fn with_tree_result_store(mut self, store: TreeResultStore) -> Self {
        self.tree_result_store = Some(store);
        self
    }

    /// Attach the project identifier used to persist step state incrementally after each step.
    pub fn with_state_project_id(mut self, project_id: ProjectId) -> Self {
        self.state_project_id = Some(project_id);
        self
    }

    /// Get a mutable reference to the snapshot store (for saving after run).
    pub fn snapshot_store_mut(&mut self) -> &mut SnapshotStore {
        &mut self.snapshot_store
    }

    /// Get a mutable reference to the tree result store, if loaded.
    pub fn tree_result_store_mut(&mut self) -> Option<&mut TreeResultStore> {
        self.tree_result_store.as_mut()
    }

    pub(super) fn ensure_tree_result_store(&mut self, project_root: &Path) {
        if self.tree_result_store.is_none() && self.config.settings.state.is_tree_mode() {
            if let Ok(project_id) = ProjectId::from_repo(project_root) {
                self.tree_result_store = Some(TreeResultStore::load(project_id.results_path()));
            }
        }
    }

    /// Run the specified workflow.
    pub fn run(&mut self, ctx: &RunContext<'_>) -> Result<WorkflowResult> {
        self.run_with_progress(ctx, None, None, |_| {})
    }

    /// Run the specified workflow with a progress callback.
    pub fn run_with_progress(
        &mut self,
        ctx: &RunContext<'_>,
        mut gap_checker: Option<&mut GapChecker<'_>>,
        mut state: Option<&mut StateStore>,
        mut on_progress: impl FnMut(RunProgress<'_>),
    ) -> Result<WorkflowResult> {
        let RunContext {
            options,
            interpolation: context,
            project_root,
            base_env,
            process_env,
        } = *ctx;
        let start = Instant::now();
        let (workflow_name, resolved_workflow) = self.resolve_target(options)?;
        let restrict_deps = workflow_name.is_none();
        let graph = self.build_graph_from_resolved_with_mode(&resolved_workflow, restrict_deps)?;
        let workflow_steps = resolved_workflow.step_names();
        let plan = build_execution_plan(&graph, &workflow_steps, options, &self.steps)?;
        let step_base_envs = self.resolve_step_base_envs(&resolved_workflow, project_root)?;
        let workflow_forced = resolved_workflow.forced_steps();

        let total = plan.steps_to_run.len();
        let run_slots_policy = RunSlotsPolicy::from_settings(
            &self.config.settings.run_slots,
            self.config.settings.defaults.slot_weight,
            project_root,
        )?;

        for skip_name in &plan.flag_skipped {
            on_progress(RunProgress::StepSkipped { name: skip_name });
        }
        for skip_name in &plan.env_skipped {
            on_progress(RunProgress::StepSkipped { name: skip_name });
        }

        self.ensure_tree_result_store(project_root);

        if self.config.settings.execution.parallel {
            return self.run_with_progress_parallel(
                super::parallel::ParallelProgressRun {
                    ctx,
                    workflow_name,
                    resolved_workflow: &resolved_workflow,
                    plan,
                    step_base_envs: &step_base_envs,
                    start,
                    run_slots: run_slots_policy.as_ref(),
                },
                gap_checker,
                state,
                on_progress,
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
        let mut workflow_cancelled = false;
        let mut cancel_lock_ids = Vec::new();
        let mut failed_steps: HashSet<String> = HashSet::new();
        let step_overrides = resolved_workflow.step_overrides_map();

        for (index, step_name) in plan.steps_to_run.iter().enumerate() {
            let step =
                self.steps
                    .get(step_name)
                    .ok_or_else(|| BivvyError::ConfigValidationError {
                        message: format!("Step '{}' not found in resolved steps", step_name),
                    })?;

            let step_forced = options.should_force(step_name)
                || workflow_forced.contains(step_name)
                || step.behavior.force;
            let step_base_env = step_base_envs.get(step_name).unwrap_or(base_env);

            let step_requires_passed =
                decision::effective_requires_passed(step, step_name, &step_overrides);
            if let Some(gate) = evaluate_required_steps_gate(
                &step_requires_passed,
                &RequiredStepsEvalContext {
                    state_settings: &self.config.settings.state,
                    tree_session: tree_session.as_ref(),
                    all_steps: &self.steps,
                    step_overrides: &step_overrides,
                    interpolation: context,
                    step_base_envs: &step_base_envs,
                    base_env,
                    process_env,
                },
                &mut self.tree_result_store,
            ) {
                if !gate.is_satisfied() && (gate.hard || !step_forced) {
                    let message = decision::format_required_steps_block_message(
                        &gate.missing_steps,
                        gate.detail.as_deref(),
                    );
                    let fail_result = StepResult::failure(step_name, Duration::ZERO, message, None);
                    on_progress(RunProgress::StepFinished {
                        name: step_name,
                        result: &fail_result,
                    });
                    all_success = false;
                    has_blocked_steps = true;
                    failed_steps.insert(step_name.clone());
                    results.push(fail_result);
                    continue;
                }
            }

            if decision::blocked_by_failure(step, &failed_steps) {
                on_progress(RunProgress::StepSkipped { name: step_name });
                all_success = false;
                failed_steps.insert(step_name.clone());
                continue;
            }

            if let Some(ref mut checker) = gap_checker {
                let provided = if options.provided_requirements.is_empty() {
                    None
                } else {
                    Some(&options.provided_requirements)
                };
                let gaps = checker.check_step(step, provided);
                let blocking: Vec<_> = gaps
                    .iter()
                    .filter(|g| !g.status.is_satisfied() && !g.status.can_proceed())
                    .collect();
                if !blocking.is_empty() {
                    let names: Vec<_> = blocking.iter().map(|g| g.requirement.as_str()).collect();
                    return Err(BivvyError::RequirementMissing {
                        requirement: names.join(", "),
                        message: format!(
                            "Step '{}' requires: {}. Run 'bivvy lint' for details.",
                            step_name,
                            names.join(", ")
                        ),
                    });
                }
            }

            if let Some(precondition) = step.execution.effective_precondition() {
                let mut evaluator =
                    CheckEvaluator::new(project_root, context, &mut self.snapshot_store)
                        .with_step(step_name);
                if let Some(wf) = workflow_name {
                    evaluator = evaluator.with_workflow(wf);
                }
                let precond_result = evaluator.evaluate(&precondition);
                if !precond_result.passed_check() {
                    let fail_result = StepResult::failure(
                        step_name,
                        Duration::ZERO,
                        format!("Precondition failed: {}", precond_result.description),
                        None,
                    );
                    on_progress(RunProgress::StepFinished {
                        name: step_name,
                        result: &fail_result,
                    });
                    if let Some(ref mut state_store) = state {
                        record_step_state(step, step_name, &fail_result, state_store, project_root);
                        if !options.dry_run {
                            persist_step_state(
                                state_store,
                                self.state_project_id.as_ref(),
                                step_name,
                            );
                        }
                    }
                    all_success = false;
                    failed_steps.insert(step_name.clone());
                    results.push(fail_result);
                    continue;
                }
            }

            let step_reuse_recorded = decision::effective_recorded_result_reuse(
                step,
                step_name,
                &step_overrides,
                self.config.settings.defaults.reuse_recorded_result,
                self.config.settings.state.is_tree_mode(),
                options.fresh,
            );
            let prepared_tree = tree_session.as_ref().and_then(|session| {
                session.prepare_step(step, &step_overrides, context, step_base_env, process_env)
            });

            if !step_forced {
                if let Some(check) = step.execution.effective_check() {
                    let mut evaluator =
                        CheckEvaluator::new(project_root, context, &mut self.snapshot_store)
                            .with_step(step_name);
                    if let Some(wf) = workflow_name {
                        evaluator = evaluator.with_workflow(wf);
                    }
                    let check_result = evaluator.evaluate(&check);
                    if check_result.passed_check() {
                        let skip_result = StepResult::skipped(step_name, check_result);
                        on_progress(RunProgress::StepFinished {
                            name: step_name,
                            result: &skip_result,
                        });
                        record_and_persist_satisfied(
                            state.as_deref_mut(),
                            self.state_project_id.as_ref(),
                            step_name,
                            false,
                            options.dry_run,
                        );
                        results.push(skip_result);
                        continue;
                    }
                } else if let Some(outcome) = evaluate_step_tree_outcome(
                    tree_session.as_ref(),
                    &mut self.tree_result_store,
                    prepared_tree.as_ref(),
                    options.dry_run,
                    step_reuse_recorded,
                ) {
                    if outcome.satisfied {
                        let skip_result = StepResult::skipped(
                            step_name,
                            CheckResult::passed(outcome.description),
                        );
                        on_progress(RunProgress::StepFinished {
                            name: step_name,
                            result: &skip_result,
                        });
                        record_and_persist_satisfied(
                            state.as_deref_mut(),
                            self.state_project_id.as_ref(),
                            step_name,
                            false,
                            options.dry_run,
                        );
                        results.push(skip_result);
                        continue;
                    }
                }
            }

            on_progress(RunProgress::StepStarting {
                name: step_name,
                index,
                total,
            });

            let exec_overrides =
                decision::resolve_step_exec_overrides(step_overrides.get(step_name));
            let step_after_always = decision::effective_after_always(
                step,
                step_name,
                &step_overrides,
                resolved_workflow.step_after_always_default(step_name),
                self.config.settings.defaults.after_always,
            );
            let exec_options = ExecutionOptions {
                force: step_forced,
                dry_run: options.dry_run,
                capture_output: true,
                secret_patterns: self.config.settings.env_vars.secret_env.clone(),
                run_lock_workflow: run_lock_workflow_name(workflow_name),
                run_lock_log_path: options.log_path.clone(),
                run_lock_override: exec_overrides.run_lock,
                timeout_override: exec_overrides.timeout,
                no_output_timeout_override: exec_overrides.no_output_timeout,
                after_always: Some(step_after_always),
                run_slots: run_slots_policy.clone(),
                slot_weight_override: exec_overrides.slot_weight,
                wait_callback: None,
                capture_tree_baseline_branch: tree_session
                    .as_ref()
                    .map(|session| session.baseline_branch().to_string()),
            };

            let step_start = Instant::now();
            let result = match execute_step(
                step,
                project_root,
                context,
                step_base_env,
                process_env,
                &exec_options,
                None,
            ) {
                Ok(result) => result,
                Err(e @ BivvyError::RunLocked { .. })
                | Err(e @ BivvyError::SlotUnavailable { .. }) => return Err(e),
                Err(e) => {
                    warn!("Step '{}' errored: {}", step_name, e);
                    StepResult::failure(step_name, step_start.elapsed(), e.to_string(), None)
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
                    persist_step_state(state_store, self.state_project_id.as_ref(), step_name);
                }
            }

            record_step_tree_outcome(
                tree_session.as_ref(),
                &mut self.tree_result_store,
                prepared_tree.as_ref(),
                &result,
                options.dry_run,
            );

            let status = result.status();

            if status == StepStatus::Completed && !options.dry_run {
                if let Some(ref captured) = result.captured_baselines {
                    captured.record_into(&mut self.snapshot_store);
                }
            }

            if status == StepStatus::Cancelled {
                all_success = false;
                workflow_cancelled = true;
                if let Some(lock_id) = result.cancel_lock_id.clone() {
                    cancel_lock_ids.push(lock_id);
                }
                results.push(result);
                break;
            }

            results.push(result);

            if status == StepStatus::Failed {
                all_success = false;
                if !step.behavior.allow_failure {
                    failed_steps.insert(step_name.clone());
                }
            }
        }

        let mut all_skipped: Vec<String> = plan.flag_skipped.into_iter().collect();
        all_skipped.extend(plan.env_skipped);

        Ok(WorkflowResult {
            workflow: run_event_workflow_name(workflow_name),
            steps: results,
            skipped: all_skipped,
            duration: start.elapsed(),
            success: all_success,
            aborted: false,
            cancelled: workflow_cancelled,
            cancel_lock_ids,
            step_reports: Vec::new(),
            has_blocked_steps,
        })
    }

    pub(super) fn resolve_target<'b>(
        &self,
        options: &'b RunOptions,
    ) -> Result<(Option<&'b str>, ResolvedWorkflow)> {
        if !options.steps.is_empty() {
            let resolved = resolve_step_list(self.config, &options.steps)?;
            Ok((None, resolved))
        } else {
            let workflow_name = options.workflow.as_deref().unwrap_or("default");
            let resolved = resolve_workflow(self.config, workflow_name)?;
            Ok((Some(workflow_name), resolved))
        }
    }

    /// Build the dependency graph for the given workflow (including any
    /// transitively included workflows).
    pub fn build_graph(&self, workflow: &str) -> Result<DependencyGraph> {
        let resolved = resolve_workflow(self.config, workflow)?;
        self.build_graph_from_resolved(&resolved)
    }

    pub(super) fn build_graph_from_resolved(
        &self,
        resolved: &ResolvedWorkflow,
    ) -> Result<DependencyGraph> {
        self.build_graph_from_resolved_with_mode(resolved, false)
    }

    pub(super) fn build_graph_from_resolved_with_mode(
        &self,
        resolved: &ResolvedWorkflow,
        restrict_deps_to_selected: bool,
    ) -> Result<DependencyGraph> {
        let overrides = resolved.step_overrides_map();
        self.build_graph_from_resolved_with_overrides(
            resolved,
            &overrides,
            restrict_deps_to_selected,
        )
    }

    pub(super) fn build_graph_from_resolved_with_overrides(
        &self,
        resolved: &ResolvedWorkflow,
        step_overrides: &HashMap<String, crate::config::schema::StepOverride>,
        restrict_deps_to_selected: bool,
    ) -> Result<DependencyGraph> {
        let workflow_step_set: HashSet<&str> =
            resolved.steps.iter().map(|s| s.name.as_str()).collect();
        let mut builder = DependencyGraph::builder();

        for entry in &resolved.steps {
            let step =
                self.steps
                    .get(&entry.name)
                    .ok_or_else(|| BivvyError::ConfigValidationError {
                        message: if restrict_deps_to_selected {
                            format!("Unknown step: {}", entry.name)
                        } else {
                            format!(
                                "Workflow '{}' references unknown step '{}'",
                                entry
                                    .workflow_chain
                                    .last()
                                    .map(String::as_str)
                                    .unwrap_or(&resolved.name),
                                entry.name
                            )
                        },
                    })?;

            let mut deps: Vec<String> = if restrict_deps_to_selected {
                step.depends_on
                    .iter()
                    .filter(|dep| workflow_step_set.contains(dep.as_str()))
                    .cloned()
                    .collect()
            } else {
                step.depends_on.clone()
            };
            let rp = decision::effective_requires_passed(step, &entry.name, step_overrides);
            for req in rp.steps {
                if workflow_step_set.contains(req.as_str())
                    && req != entry.name
                    && !deps.contains(&req)
                {
                    deps.push(req);
                }
            }
            builder = builder.add_step(entry.name.clone(), deps);
        }

        builder.build()
    }

    /// Compute per-step YAML base environments for steps originating in
    /// included workflows. Direct steps of the outer workflow fall back to
    /// `RunContext::base_env`.
    pub(super) fn resolve_step_base_envs(
        &self,
        resolved: &ResolvedWorkflow,
        project_root: &Path,
    ) -> Result<HashMap<String, HashMap<String, String>>> {
        let has_global_env = !self.config.settings.env_vars.env.is_empty()
            || self.config.settings.env_vars.env_file.is_some();

        let mut chain_cache: HashMap<Vec<String>, HashMap<String, String>> = HashMap::new();
        let mut step_envs: HashMap<String, HashMap<String, String>> = HashMap::new();

        for step in &resolved.steps {
            if step.workflow_chain.len() <= 1 {
                continue;
            }
            let chain_has_yaml_env = has_global_env
                || step.workflow_chain.iter().any(|wf_name| {
                    self.config
                        .workflows
                        .get(wf_name)
                        .is_some_and(|w| !w.env.is_empty() || w.env_file.is_some())
                });
            if !chain_has_yaml_env {
                continue;
            }

            if let Some(cached) = chain_cache.get(&step.workflow_chain) {
                step_envs.insert(step.name.clone(), cached.clone());
            } else {
                let env_map = build_yaml_env_stack_for_chain(
                    self.config,
                    &step.workflow_chain,
                    project_root,
                )?
                .resolve();
                chain_cache.insert(step.workflow_chain.clone(), env_map.clone());
                step_envs.insert(step.name.clone(), env_map);
            }
        }

        Ok(step_envs)
    }
}

pub(super) fn run_event_workflow_name(workflow_name: Option<&str>) -> String {
    workflow_name.unwrap_or("(none)").to_string()
}

pub(super) fn run_lock_workflow_name(workflow_name: Option<&str>) -> Option<String> {
    Some(workflow_name.unwrap_or("(step)").to_string())
}

/// Record a step's result in the state store.
pub(super) fn record_step_state(
    _step: &ResolvedStep,
    step_name: &str,
    result: &StepResult,
    state: &mut StateStore,
    _project_root: &Path,
) {
    let state_status = match result.status() {
        StepStatus::Completed => crate::state::StepStatus::Success,
        StepStatus::Failed => crate::state::StepStatus::Failed,
        StepStatus::Skipped => crate::state::StepStatus::Skipped,
        StepStatus::Cancelled => crate::state::StepStatus::Cancelled,
        _ => crate::state::StepStatus::NeverRun,
    };
    state.record_step_result_with_error(
        step_name,
        state_status,
        result.duration,
        result.error.clone(),
    );
}

pub(super) fn persist_step_state(
    state_store: &mut StateStore,
    project_id: Option<&ProjectId>,
    step_name: &str,
) {
    if let Some(pid) = project_id {
        if let Err(err) = state_store.save(pid) {
            warn!("Failed to persist step state for '{}': {}", step_name, err);
        }
    }
}

pub(super) fn record_and_persist_satisfied(
    state: Option<&mut StateStore>,
    project_id: Option<&ProjectId>,
    step_name: &str,
    from_history: bool,
    dry_run: bool,
) {
    if dry_run {
        return;
    }
    let Some(state_store) = state else {
        return;
    };
    state_store.record_step_satisfied(step_name, from_history);
    persist_step_state(state_store, project_id, step_name);
}

/// Record a UI-executed or satisfied step result into `state` and flush to disk
/// when a `ProjectId` is attached, so partial runs survive interruptions.
pub(super) fn record_and_persist_step_result(
    state: Option<&mut StateStore>,
    project_id: Option<&ProjectId>,
    result: &StepResult,
    dry_run: bool,
) {
    if dry_run {
        return;
    }
    if result.was_check_passed() {
        record_and_persist_satisfied(
            state,
            project_id,
            &result.name,
            result.satisfied_from_history,
            dry_run,
        );
        return;
    }
    if !result.actually_executed() {
        return;
    }
    let Some(state_store) = state else {
        return;
    };

    let status = match result.status() {
        StepStatus::Completed => crate::state::StepStatus::Success,
        StepStatus::Failed => crate::state::StepStatus::Failed,
        StepStatus::Cancelled => crate::state::StepStatus::Cancelled,
        _ => crate::state::StepStatus::NeverRun,
    };
    state_store.record_step_result_with_error(
        &result.name,
        status,
        result.duration,
        result.error.clone(),
    );
    persist_step_state(state_store, project_id, &result.name);
}

#[cfg(test)]
#[path = "workflow_tests.rs"]
mod tests;
