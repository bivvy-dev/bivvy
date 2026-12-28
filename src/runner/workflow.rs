//! Workflow execution orchestration.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::{Check, CheckResult};
use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::config::{
    build_yaml_env_stack_for_chain, resolve_step_list, resolve_workflow, BivvyConfig,
    ResolvedWorkflow,
};
use crate::error::{BivvyError, Result};
use crate::logging::EventBus;
use crate::requirements::checker::GapChecker;
use crate::requirements::installer::{self, InstallerContext};
use crate::snapshots::SnapshotStore;
use crate::state::satisfaction::SatisfactionCache;
use crate::state::{ProjectId, StateStore, StepResultStore};
use crate::steps::{execute_step, ExecutionOptions, ResolvedStep, StepResult, StepStatus};

use super::decision;
use super::dependency::{DependencyGraph, SkipBehavior};
use super::json_report::{StepRunDecision, StepRunReport};
use super::plan::build_execution_plan;
use super::prerequisites::{SilentProvider, ToolsWithoutAsking};
use super::required_steps::{
    RepeatedFlags, RequiredStepsCheck, RequiredStepsVerdict, StartRefusal,
};
use super::result_reuse::{ResultSession, RunScope, SharedResults};
use super::run_progress::{RunProgress as StepsOfRun, StepVisit};
use super::run_slots::RunSlotsPolicy;
use super::satisfaction::collect_named_check_results;
use super::skip_decision::{decide_skip, SkipInputs, StepHistory};
use super::step_input_scope::StepInputScope;
use super::step_queue::StepQueue;
use super::tool_lookup::ToolsOnDemand;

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
    pub(super) state_project_id: Option<ProjectId>,
    pub(super) step_results: Option<SharedResults>,
    pub(super) installer: InstallerContext,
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
            .any(|s| !s.success && !s.skipped && !s.cancelled && !s.was_blocked())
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
    /// Run every step in the workflow without asking, whatever its checks and earlier
    /// results say.
    pub force_all: bool,
    /// Dry run mode.
    pub dry_run: bool,
    /// Requirements that are provided by the environment and should skip gap checks.
    pub provided_requirements: HashSet<String>,
    /// Active environment name for only_environments filtering.
    pub active_environment: Option<String>,
    /// Use the diagnostic funnel pipeline for error recovery.
    pub diagnostic_funnel: bool,
    /// Ignore recorded results for this run. Steps whose own checks pass are still
    /// skipped.
    pub fresh: bool,
    /// Active JSONL session log path, if structured logging is enabled.
    pub log_path: Option<std::path::PathBuf>,
    /// Flags that a suggested command has to repeat.
    pub repeated_flags: RepeatedFlags,
    /// Show why each step runs.
    pub show_run_reasons: bool,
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

/// What went wrong so far in a run without a UI.
#[derive(Default)]
pub(super) struct RunTally {
    /// Steps that failed or were blocked, so the steps that depend on them can't run.
    pub failed_steps: HashSet<String>,
    pub has_blocked_steps: bool,
    pub has_problem: bool,
}

impl RunTally {
    /// Record a step that was not allowed to start.
    pub fn record_blocked(
        &mut self,
        result: &StepResult,
        progress: &StepsOfRun,
        on_progress: &mut impl FnMut(RunProgress<'_>),
    ) {
        let name = &result.name;
        on_progress(RunProgress::StepFinished { name, result });
        progress.note(name, StepVisit::Blocked);
        self.has_problem = true;
        self.has_blocked_steps = true;
        self.failed_steps.insert(name.clone());
    }
}

impl<'a> WorkflowRunner<'a> {
    /// Create a new workflow runner with an in-memory snapshot store.
    pub fn new(config: &'a BivvyConfig, steps: HashMap<String, ResolvedStep>) -> Self {
        Self {
            config,
            steps,
            snapshot_store: SnapshotStore::empty(),
            state_project_id: None,
            step_results: None,
            installer: installer::default_context(),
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
            state_project_id: None,
            step_results: None,
            installer: installer::default_context(),
        }
    }

    /// Attach the store that recorded step results are read from and saved to.
    ///
    /// Without it, no recorded result is reused and none is saved.
    pub fn with_step_results(mut self, store: StepResultStore) -> Self {
        self.step_results = Some(SharedResults::new(store));
        self
    }

    /// Replace how missing tools are installed and activated.
    pub fn with_installer(mut self, installer: InstallerContext) -> Self {
        self.installer = installer;
        self
    }

    /// Return the recorded step results used by the run, if any are attached.
    pub fn step_results(&self) -> Option<&SharedResults> {
        self.step_results.as_ref()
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

    /// Run the specified workflow.
    pub fn run(&mut self, ctx: &RunContext<'_>) -> Result<WorkflowResult> {
        self.run_with_progress(ctx, None, None, |_| {})
    }

    /// Run the specified workflow with a progress callback.
    pub fn run_with_progress(
        &mut self,
        ctx: &RunContext<'_>,
        gap_checker: Option<&mut GapChecker<'_>>,
        state: Option<&mut StateStore>,
        on_progress: impl FnMut(RunProgress<'_>),
    ) -> Result<WorkflowResult> {
        let (_, resolved_workflow) = self.resolve_target(ctx.options)?;
        let replaced = self.apply_env_overrides(&resolved_workflow.step_overrides_map());
        let result = self.run_steps_with_progress(ctx, gap_checker, state, on_progress);
        self.steps.extend(replaced);
        result
    }

    /// Give each step the variables that an override sets for it, and return the
    /// changed steps as they were before.
    pub(super) fn apply_env_overrides(
        &mut self,
        step_overrides: &HashMap<String, StepOverride>,
    ) -> HashMap<String, ResolvedStep> {
        let mut replaced = HashMap::new();
        for (name, step_override) in step_overrides {
            if step_override.env.is_empty() {
                continue;
            }
            if let Some(step) = self.steps.get_mut(name) {
                replaced.insert(name.clone(), step.clone());
                step.env_vars.env.extend(step_override.env.clone());
            }
        }
        replaced
    }

    fn run_steps_with_progress(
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
            ..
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

        let mut results: Vec<StepResult> = Vec::new();
        let mut tally = RunTally::default();
        let mut workflow_cancelled = false;
        let mut cancel_lock_ids = Vec::new();
        let mut named_check_results: HashMap<String, CheckResult> = HashMap::new();
        let step_overrides = resolved_workflow.step_overrides_map();
        let recorded_results = ResultSession::new(
            self.step_results.clone(),
            RunScope::for_run(
                self.config,
                &self.steps,
                ctx,
                workflow_name,
                &step_overrides,
                &step_base_envs,
            ),
        )?
        .with_baselines(self.snapshot_store.run_baselines())
        .with_snapshots(&self.snapshot_store)
        .with_plan(&workflow_steps, &plan.steps_to_run);

        let tools = SilentProvider {
            session: &recorded_results,
            options,
            installer: &self.installer,
        };

        let mut queue = StepQueue::new(&plan.steps_to_run);
        let mut refused: Option<StartRefusal> = None;
        while let Some((index, step_name)) = queue.next() {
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

            let progress = recorded_results.progress();
            let tools_of_required_steps =
                ToolsOnDemand::new(&recorded_results, gap_checker.as_deref_mut());
            let verdict = match refused.take() {
                Some(refusal) => RequiredStepsVerdict::from(refusal),
                None => RequiredStepsCheck {
                    session: &recorded_results,
                    interpolation: context,
                    snapshot_store: &mut self.snapshot_store,
                    state: state.as_deref(),
                    interactive: false,
                    tools: &tools_of_required_steps,
                }
                .check(step),
            };
            match verdict {
                RequiredStepsVerdict::Met => {}
                RequiredStepsVerdict::RunFirst(first) => {
                    results.retain(|result| !first.contains(&result.name));
                    queue.run_first(&first, index);
                    continue;
                }
                RequiredStepsVerdict::Blocked(block) => {
                    let fail_result = StepResult::blocked(step_name, block.message());
                    tally.record_blocked(&fail_result, progress, &mut on_progress);
                    results.push(fail_result);
                    continue;
                }
            }

            if decision::blocked_by_failure(step, &tally.failed_steps) {
                progress.note(step_name, StepVisit::Blocked);
                on_progress(RunProgress::StepSkipped { name: step_name });
                tally.has_problem = true;
                tally.failed_steps.insert(step_name.clone());
                continue;
            }

            let own_tools = ToolsOnDemand::new(&recorded_results, gap_checker.as_deref_mut());
            let input_scope = StepInputScope {
                session: &recorded_results,
                step,
                interpolation: context,
                interactive: false,
                tools: &own_tools,
            };
            if let Some(precondition) = step.execution.effective_precondition() {
                let mut evaluator =
                    CheckEvaluator::new(project_root, context, &mut self.snapshot_store)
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
                            queue.run_first(&[], index);
                            continue;
                        }
                        ToolsWithoutAsking::Blocked(reason) => {
                            let blocked = StepResult::blocked(step_name, reason.message());
                            tally.record_blocked(&blocked, progress, &mut on_progress);
                            results.push(blocked);
                            continue;
                        }
                    }
                    let fail_result = StepResult::blocked(
                        step_name,
                        format!("Precondition failed: {}", precond_result.description),
                    );
                    tally.record_blocked(&fail_result, progress, &mut on_progress);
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
                    results.push(fail_result);
                    continue;
                }
            }

            let mut evaluator =
                CheckEvaluator::new(project_root, context, &mut self.snapshot_store)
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
                            self.state_project_id.as_ref(),
                            step_name,
                            decision.is_from_history(),
                            options.dry_run,
                        );
                    }
                    progress.note(step_name, decision.visit());
                    results.push(skip_result);
                    continue;
                }
            }

            match tools.provide_for_run(step, gap_checker.as_deref_mut()) {
                ToolsWithoutAsking::Unchanged => {}
                ToolsWithoutAsking::Activated => {
                    queue.run_first(&[], index);
                    continue;
                }
                ToolsWithoutAsking::Blocked(reason) => {
                    let blocked = StepResult::blocked(step_name, reason.message());
                    tally.record_blocked(&blocked, progress, &mut on_progress);
                    results.push(blocked);
                    continue;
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
                recorder,
                check_search_path: recorded_results.check_search_path(step),
            };

            let step_start = Instant::now();
            let result = match execute_step(
                step,
                project_root,
                context,
                step_base_env,
                &recorded_results.process_env(),
                &exec_options,
                None,
            ) {
                Ok(result) => result,
                Err(BivvyError::RequiredStepsUnmet(refusal)) => {
                    refused = Some(refusal);
                    queue.run_first(&[], index);
                    continue;
                }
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

            let status = result.status();
            note_attempt(progress, step_name, status, options.dry_run);

            if status == StepStatus::Completed && !options.dry_run {
                if let Some(ref captured) = result.captured_baselines {
                    captured.record_into(&mut self.snapshot_store);
                }
            }

            if status == StepStatus::Cancelled {
                tally.has_problem = true;
                workflow_cancelled = true;
                if let Some(lock_id) = result.cancel_lock_id.clone() {
                    cancel_lock_ids.push(lock_id);
                }
                results.push(result);
                break;
            }

            results.push(result);

            if status == StepStatus::Failed {
                tally.has_problem = true;
                if !step.behavior.allow_failure {
                    tally.failed_steps.insert(step_name.clone());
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
            success: !tally.has_problem,
            aborted: false,
            cancelled: workflow_cancelled,
            cancel_lock_ids,
            step_reports: Vec::new(),
            has_blocked_steps: tally.has_blocked_steps,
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
        step_overrides: &HashMap<String, StepOverride>,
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
            for req in rp {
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
        let mut workflow_envs: HashMap<&str, HashMap<String, String>> = HashMap::new();
        let mut step_envs: HashMap<String, HashMap<String, String>> = HashMap::new();

        for step in &resolved.steps {
            let [_, .., writer] = step.workflow_chain.as_slice() else {
                continue;
            };
            let env = match workflow_envs.entry(writer) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(unknown) => unknown.insert(
                    build_yaml_env_stack_for_chain(
                        self.config,
                        &step.workflow_chain,
                        project_root,
                    )?
                    .resolve(),
                ),
            };
            step_envs.insert(step.name.clone(), env.clone());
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

/// Note in `progress` how an attempt to run a step ended.
pub(super) fn note_attempt(
    progress: &StepsOfRun,
    step_name: &str,
    status: StepStatus,
    dry_run: bool,
) {
    let succeeded = status == StepStatus::Completed;
    if dry_run && succeeded {
        progress.note(step_name, StepVisit::DryRun);
    } else {
        progress.note_attempt_over(step_name, succeeded);
    }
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
            result.satisfied_from_history(),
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

#[cfg(test)]
mod included_workflow_tests;

#[cfg(all(test, unix))]
mod secret_recovery_tests;
