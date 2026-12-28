//! Step decision engine.
//!
//! The `evaluate_step()` function is the single entry point for the decision matrix.
//! It evaluates a step through the full hierarchy: resolve dependencies (recursive),
//! blocks, force, satisfaction, and prompt decisions.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::checks::evaluator::CheckEvaluator;
use crate::checks::CheckResult;
use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::runner::decision::{effective_auto_run, BlockReason, SkipReason, StepDecision};
use crate::runner::required_steps::RequiredStepsBlock;
use crate::runner::rerun_policy::RerunAction;
use crate::runner::satisfaction::ComputedSatisfaction;
use crate::runner::skip_decision::{decide_skip, SkipInputs, StepHistory};
use crate::runner::step_input_scope::StepInputScope;
use crate::secrets::OutputMasker;
use crate::snapshots::SnapshotStore;
use crate::state::satisfaction::{SatisfactionCache, SatisfactionRecord};
use crate::state::StateStore;
use crate::steps::ResolvedStep;

/// Result of evaluating a step through the decision engine.
#[derive(Debug, Clone)]
pub struct EvaluationResult {
    /// The decision for this step.
    pub decision: StepDecision,
    /// Why the decision was made (human-readable).
    pub reason: String,
    /// Computed satisfaction details (if satisfaction was evaluated).
    pub satisfaction: Option<ComputedSatisfaction>,
    /// Why the step runs, if it does. Set also when the user is asked first.
    pub run_reason: Option<String>,
}

impl EvaluationResult {
    fn undecided(decision: StepDecision, reason: String) -> Self {
        Self {
            decision,
            reason,
            satisfaction: None,
            run_reason: None,
        }
    }

    /// Hide the secret values that `masker` knows in everything this says.
    pub(super) fn masked_with(mut self, masker: &OutputMasker) -> Self {
        self.reason = masker.mask(&self.reason);
        self.run_reason = self.run_reason.map(|reason| masker.mask(&reason));
        if let Some(satisfaction) = &mut self.satisfaction {
            satisfaction.description = masker.mask(&satisfaction.description);
        }
        if let StepDecision::Block {
            reason: BlockReason::PreconditionFailed { description },
        } = &mut self.decision
        {
            *description = masker.mask(description);
        }
        self
    }

    pub(super) fn will_run(&self) -> bool {
        matches!(
            self.decision,
            StepDecision::AutoRun | StepDecision::Run | StepDecision::Prompt { .. }
        )
    }

    pub(super) fn is_blocked_by_precondition(&self) -> bool {
        matches!(
            self.decision,
            StepDecision::Block {
                reason: BlockReason::PreconditionFailed { .. }
            }
        )
    }

    fn asking(prompt: &str, step_name: &str, reason: &str, run_reason: String) -> Self {
        Self {
            decision: StepDecision::Prompt {
                prompt_key: format!("{prompt}_{step_name}"),
            },
            reason: reason.to_string(),
            satisfaction: None,
            run_reason: Some(run_reason),
        }
    }
}

/// Context needed by the decision engine to evaluate steps.
pub struct EngineContext<'a> {
    /// All resolved steps in the workflow.
    pub steps: &'a HashMap<String, ResolvedStep>,
    /// Project root directory.
    pub project_root: &'a Path,
    /// Interpolation context for check evaluation.
    pub interpolation: &'a InterpolationContext,
    /// Snapshot store for change checks.
    pub snapshot_store: &'a mut SnapshotStore,
    /// State store for execution history.
    pub state: Option<&'a StateStore>,
    /// Per-step workflow overrides.
    pub step_overrides: &'a HashMap<String, StepOverride>,
    /// Steps forced to re-run via --force flag.
    pub force: &'a HashSet<String>,
    /// Whether every step in this workflow should be forced (--force-all).
    pub force_all: bool,
    /// Pre-evaluated named check results for cross-step refs.
    pub named_check_results: &'a HashMap<String, CheckResult>,
    /// Satisfaction cache (two-layer).
    pub satisfaction_cache: &'a mut SatisfactionCache,
    /// Steps that have already been evaluated this session (decision cache).
    /// Maps step name -> evaluation result.
    pub evaluated: HashMap<String, EvaluationResult>,
    /// Steps that failed execution (set by the orchestrator after execution).
    pub failed_steps: &'a HashSet<String>,
    /// Steps that were blocked before executing (set by the orchestrator).
    pub blocked_steps: &'a HashSet<String>,
    /// Steps the user explicitly skipped.
    pub user_skipped_steps: &'a HashSet<String>,
    /// Steps confirmed as satisfied.
    pub satisfied_steps: &'a HashSet<String>,
    /// Workflow name for workflow-scoped snapshot keys.
    pub workflow_name: Option<&'a str>,
    /// Recorded results to compare the step with.
    pub history: Option<StepHistory<'a>>,
    /// Whether the user can be asked.
    pub interactive: bool,
    /// Why this step cannot run, when steps in its `requires_passed` have not passed.
    pub required_steps_block: Option<&'a RequiredStepsBlock>,
}

/// Evaluate a step through the full decision matrix.
///
/// This is the single entry point for step decisions. It evaluates the step
/// through the hierarchy defined in the plan:
///
/// 1. Check decision cache (return early if already evaluated this session)
/// 2. Blocks (dependency failed/blocked, precondition failed)
/// 3. Force → Run, or Prompt when only the step sets `force` and it asks first
/// 4. Compute satisfaction (satisfied_when > checks > recorded results)
/// 5. Satisfied → AutoSkip
/// 6. Not satisfied → sensitive? Prompt : confirm? Prompt : AutoRun
pub fn evaluate_step(step_name: &str, ctx: &mut EngineContext<'_>) -> EvaluationResult {
    if let Some(cached) = ctx.evaluated.get(step_name) {
        return cached.clone();
    }
    let Some(step) = ctx.steps.get(step_name) else {
        return EvaluationResult::undecided(
            StepDecision::Block {
                reason: BlockReason::DependencyFailed {
                    dependency: step_name.to_string(),
                },
            },
            format!("Step '{}' not found", step_name),
        );
    };
    let result = blocked(step, step_name, ctx)
        .or_else(|| forced(step, step_name, ctx))
        .unwrap_or_else(|| decide_by_satisfaction(step, step_name, ctx));
    ctx.evaluated.insert(step_name.to_string(), result.clone());
    result
}

fn blocked(
    step: &ResolvedStep,
    step_name: &str,
    ctx: &mut EngineContext<'_>,
) -> Option<EvaluationResult> {
    if let Some(blocked) = required_steps_block(ctx) {
        return Some(blocked);
    }
    if let Some(blocked) = dependency_block(step, ctx) {
        return Some(blocked);
    }
    if let Some(precondition) = step.execution.effective_precondition() {
        let scope = input_scope(step, ctx);
        let precond_result =
            step_evaluator(step, step_name, ctx, scope.as_ref()).evaluate(&precondition);
        if !precond_result.passed_check() {
            return Some(EvaluationResult::undecided(
                StepDecision::Block {
                    reason: BlockReason::PreconditionFailed {
                        description: precond_result.description.clone(),
                    },
                },
                format!("precondition failed: {}", precond_result.description),
            ));
        }
    }
    None
}

fn required_steps_block(ctx: &EngineContext<'_>) -> Option<EvaluationResult> {
    let reason = BlockReason::RequiredStepsNotPassed(ctx.required_steps_block?.clone());
    let message = reason.message();
    Some(EvaluationResult::undecided(
        StepDecision::Block { reason },
        message,
    ))
}

fn dependency_block(step: &ResolvedStep, ctx: &EngineContext<'_>) -> Option<EvaluationResult> {
    let find = |is_blocking: &dyn Fn(&String) -> bool| {
        step.depends_on.iter().find(|dep| is_blocking(dep)).cloned()
    };
    let (reason, message) = if let Some(dependency) = find(&|dep| ctx.failed_steps.contains(dep)) {
        let message = format!("dependency '{}' failed", dependency);
        (BlockReason::DependencyFailed { dependency }, message)
    } else if let Some(dependency) = find(&|dep| ctx.blocked_steps.contains(dep)) {
        let message = format!("dependency '{}' not satisfied", dependency);
        (BlockReason::DependencyUnsatisfied { dependency }, message)
    } else {
        let dependency = find(&|dep| {
            ctx.user_skipped_steps.contains(dep) && !ctx.satisfied_steps.contains(dep)
        })?;
        let message = format!("dependency '{}' skipped and not satisfied", dependency);
        (BlockReason::DependencySkipped { dependency }, message)
    };
    Some(EvaluationResult::undecided(
        StepDecision::Block { reason },
        message,
    ))
}

fn input_scope<'a>(step: &'a ResolvedStep, ctx: &EngineContext<'a>) -> Option<StepInputScope<'a>> {
    let history = ctx.history?;
    Some(StepInputScope {
        session: history.session,
        step,
        interpolation: ctx.interpolation,
        interactive: ctx.interactive,
        tools: history.tools,
    })
}

fn step_evaluator<'c>(
    step: &ResolvedStep,
    step_name: &str,
    ctx: &'c mut EngineContext<'_>,
    scope: Option<&'c StepInputScope<'c>>,
) -> CheckEvaluator<'c> {
    let evaluator = CheckEvaluator::new(ctx.project_root, ctx.interpolation, ctx.snapshot_store)
        .with_step(step_name)
        .with_step_inputs(&step.inputs);
    let evaluator = match ctx.history {
        Some(history) => evaluator
            .with_command_observer(history.session)
            .with_search_path(history.session.check_search_path(step)),
        None => evaluator,
    };
    let evaluator = match scope {
        Some(scope) => evaluator.with_input_scope(scope),
        None => evaluator,
    };
    match ctx.workflow_name {
        Some(workflow_name) => evaluator.with_workflow(workflow_name),
        None => evaluator,
    }
}

fn is_forced_for_this_run(step_name: &str, ctx: &EngineContext<'_>) -> bool {
    ctx.force_all || ctx.force.contains(step_name)
}

fn forced(
    step: &ResolvedStep,
    step_name: &str,
    ctx: &EngineContext<'_>,
) -> Option<EvaluationResult> {
    let forced = "forced".to_string();
    if is_forced_for_this_run(step_name, ctx) {
        return Some(EvaluationResult {
            run_reason: Some(forced.clone()),
            ..EvaluationResult::undecided(StepDecision::Run, forced)
        });
    }
    if !step.behavior.force {
        return None;
    }
    Some(
        confirmation(step, step_name, &forced).unwrap_or_else(|| EvaluationResult {
            run_reason: Some(forced.clone()),
            ..EvaluationResult::undecided(StepDecision::Run, forced.clone())
        }),
    )
}

fn confirmation(
    step: &ResolvedStep,
    step_name: &str,
    run_reason: &str,
) -> Option<EvaluationResult> {
    let (prompt, reason) = if step.behavior.sensitive {
        ("sensitive", "sensitive step requires confirmation")
    } else if step.behavior.confirm {
        ("confirm", "step requires confirmation")
    } else {
        return None;
    };
    Some(EvaluationResult::asking(
        prompt,
        step_name,
        reason,
        run_reason.to_string(),
    ))
}

fn decide_by_satisfaction(
    step: &ResolvedStep,
    step_name: &str,
    ctx: &mut EngineContext<'_>,
) -> EvaluationResult {
    let inputs = SkipInputs {
        step,
        step_overrides: ctx.step_overrides,
        interpolation: ctx.interpolation,
        named_check_results: ctx.named_check_results,
        history: ctx.history,
        state: ctx.state,
        interactive: ctx.interactive,
    };
    let scope = input_scope(step, ctx);
    let decision = decide_skip(
        &inputs,
        &mut step_evaluator(step, step_name, ctx, scope.as_ref()),
    );
    let computed = decision.computed;
    let description = computed.description.clone();

    if matches!(decision.action, RerunAction::Satisfied | RerunAction::Ask) {
        let record = SatisfactionRecord {
            satisfied: true,
            source: computed.source.clone(),
            recorded_at: chrono::Utc::now(),
            evidence: computed.evidence.clone(),
            config_hash: None,
            step_hash: None,
        };
        ctx.satisfaction_cache.store(step_name, record);
    }

    let result = match decision.action {
        RerunAction::Satisfied => EvaluationResult::undecided(
            StepDecision::Skip {
                reason: SkipReason::AutoSatisfied,
            },
            description,
        ),
        RerunAction::Ask => EvaluationResult::asking(
            "rerun",
            step_name,
            &description,
            "asked to run again".to_string(),
        ),
        RerunAction::PolicySkip => EvaluationResult::undecided(
            StepDecision::Skip {
                reason: SkipReason::PromptPolicy,
            },
            SkipReason::PromptPolicy.message().to_string(),
        ),
        RerunAction::Run { reason } => run_or_ask(step, step_name, ctx, reason),
    };
    EvaluationResult {
        satisfaction: Some(computed),
        ..result
    }
}

fn run_or_ask(
    step: &ResolvedStep,
    step_name: &str,
    ctx: &EngineContext<'_>,
    run_reason: String,
) -> EvaluationResult {
    if let Some(asking) = confirmation(step, step_name, &run_reason) {
        return asking;
    }
    if !effective_auto_run(step, step_name, ctx.step_overrides) {
        return EvaluationResult::asking(
            "autorun",
            step_name,
            "auto_run disabled - awaiting user confirmation",
            run_reason,
        );
    }
    EvaluationResult {
        run_reason: Some(run_reason.clone()),
        ..EvaluationResult::undecided(StepDecision::AutoRun, run_reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::required_steps::{RepeatedFlags, UnmetStep};
    use crate::runner::result_reuse::{ResultSession, RunScope, SharedResults};
    use crate::runner::tool_lookup::StepTools;
    use crate::state::StepResultStore;
    use crate::steps::StepResult;
    use crate::steps::{
        ResolvedBehavior, ResolvedEnvironmentVars, ResolvedExecution, ResolvedHooks,
        ResolvedOutput, ResolvedScoping, ResolvedStep,
    };

    fn make_step(name: &str, depends_on: Vec<String>) -> ResolvedStep {
        ResolvedStep {
            name: name.to_string(),
            title: name.to_string(),
            description: None,
            depends_on,
            requires: vec![],
            inputs: HashMap::new(),
            satisfied_when: vec![],
            execution: ResolvedExecution {
                command: format!("echo {}", name),
                ..Default::default()
            },
            env_vars: ResolvedEnvironmentVars::default(),
            behavior: ResolvedBehavior::default(),
            hooks: ResolvedHooks::default(),
            output: ResolvedOutput::default(),
            scoping: ResolvedScoping::default(),
        }
    }
    static EMPTY_OVERRIDES: std::sync::LazyLock<HashMap<String, StepOverride>> =
        std::sync::LazyLock::new(HashMap::new);
    static EMPTY_FORCE: std::sync::LazyLock<HashSet<String>> =
        std::sync::LazyLock::new(HashSet::new);
    static EMPTY_NAMED_CHECKS: std::sync::LazyLock<HashMap<String, CheckResult>> =
        std::sync::LazyLock::new(HashMap::new);
    static EMPTY_BLOCKED: std::sync::LazyLock<HashSet<String>> =
        std::sync::LazyLock::new(HashSet::new);

    static EMPTY_ENV: std::sync::LazyLock<HashMap<String, String>> =
        std::sync::LazyLock::new(HashMap::new);
    static EMPTY_BASE_ENVS: std::sync::LazyLock<HashMap<String, HashMap<String, String>>> =
        std::sync::LazyLock::new(HashMap::new);
    static NO_FLAGS: std::sync::LazyLock<RepeatedFlags> =
        std::sync::LazyLock::new(Default::default);
    static FOLDER_MODE: std::sync::LazyLock<crate::config::StateSettings> =
        std::sync::LazyLock::new(Default::default);

    fn results_with_a_pass<'a>(
        step: &str,
        project_root: &'a Path,
        steps: &'a HashMap<String, ResolvedStep>,
        results_folder: &Path,
    ) -> ResultSession<'a> {
        let store = StepResultStore::load(results_folder.join("step-results.json"));
        let session = ResultSession::new(
            Some(SharedResults::new(store)),
            RunScope {
                state_settings: &FOLDER_MODE,
                project_root,
                workflow_name: None,
                active_environment: None,
                steps,
                step_overrides: &EMPTY_OVERRIDES,
                step_base_envs: &EMPTY_BASE_ENVS,
                base_env: &EMPTY_ENV,
                process_env: &EMPTY_ENV,
                provided_requirements: &EMPTY_BLOCKED,
                reuse_default: None,
                fresh: false,
                has_workflow_env: false,
                repeated_flags: &NO_FLAGS,
            },
        )
        .unwrap();
        let recorder = session
            .recorder(
                &steps[step],
                &InterpolationContext::new(),
                StepTools::new(),
                None,
            )
            .unwrap();
        recorder.start().unwrap();
        let duration = std::time::Duration::from_secs(1);
        recorder.finish(&Ok(StepResult::success(step, duration, Some(0), None)));
        drop(recorder);
        session
    }

    fn make_context<'a>(
        steps: &'a HashMap<String, ResolvedStep>,
        snapshot_store: &'a mut SnapshotStore,
        interpolation: &'a InterpolationContext,
        satisfaction_cache: &'a mut SatisfactionCache,
        failed_steps: &'a HashSet<String>,
        user_skipped_steps: &'a HashSet<String>,
        satisfied_steps: &'a HashSet<String>,
    ) -> EngineContext<'a> {
        EngineContext {
            steps,
            project_root: Path::new("/tmp"),
            interpolation,
            snapshot_store,
            state: None,
            step_overrides: &EMPTY_OVERRIDES,
            force: &EMPTY_FORCE,
            force_all: false,
            named_check_results: &EMPTY_NAMED_CHECKS,
            satisfaction_cache,
            evaluated: HashMap::new(),
            failed_steps,
            blocked_steps: &EMPTY_BLOCKED,
            user_skipped_steps,
            satisfied_steps,
            workflow_name: None,
            history: None,
            interactive: true,
            required_steps_block: None,
        }
    }

    #[test]
    fn fresh_step_no_checks_auto_runs() {
        let mut steps = HashMap::new();
        steps.insert("build".to_string(), make_step("build", vec![]));

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("build", &mut ctx);
        assert_eq!(result.decision, StepDecision::AutoRun);
    }

    #[test]
    fn failed_dependency_blocks() {
        let mut steps = HashMap::new();
        steps.insert("a".to_string(), make_step("a", vec![]));
        steps.insert("b".to_string(), make_step("b", vec!["a".to_string()]));

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let mut failed = HashSet::new();
        failed.insert("a".to_string());
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("b", &mut ctx);
        assert!(matches!(
            result.decision,
            StepDecision::Block {
                reason: BlockReason::DependencyFailed { .. }
            }
        ));
        if let StepDecision::Block {
            reason: BlockReason::DependencyFailed { dependency },
        } = &result.decision
        {
            assert_eq!(dependency, "a");
        } else {
            panic!("expected DependencyFailed with dependency name");
        }
    }

    #[test]
    fn blocked_dependency_returns_dependency_unsatisfied() {
        let mut steps = HashMap::new();
        steps.insert("a".to_string(), make_step("a", vec![]));
        steps.insert("b".to_string(), make_step("b", vec!["a".to_string()]));

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let mut blocked = HashSet::new();
        blocked.insert("a".to_string());
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        ctx.blocked_steps = &blocked;

        let result = evaluate_step("b", &mut ctx);
        assert_eq!(
            result.decision,
            StepDecision::Block {
                reason: BlockReason::DependencyUnsatisfied {
                    dependency: "a".to_string(),
                },
            }
        );
    }

    #[test]
    fn force_bypasses_satisfaction() {
        let mut steps = HashMap::new();
        steps.insert("build".to_string(), make_step("build", vec![]));

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();
        let mut force = HashSet::new();
        force.insert("build".to_string());

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        ctx.force = &force;

        let result = evaluate_step("build", &mut ctx);
        assert_eq!(result.decision, StepDecision::Run);
    }

    #[test]
    fn step_level_force_bypasses_satisfaction() {
        let mut steps = HashMap::new();
        let mut step = make_step("build", vec![]);
        step.behavior.force = true;
        steps.insert("build".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("build", &mut ctx);
        assert_eq!(
            result.decision,
            StepDecision::Run,
            "step.behavior.force should force the step to run"
        );
    }

    #[test]
    fn force_all_bypasses_satisfaction_for_unnamed_step() {
        let mut steps = HashMap::new();
        steps.insert("build".to_string(), make_step("build", vec![]));

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        ctx.force_all = true;

        let result = evaluate_step("build", &mut ctx);
        assert_eq!(result.decision, StepDecision::Run);
    }

    #[test]
    fn sensitive_step_prompts() {
        let mut step = make_step("deploy", vec![]);
        step.behavior.sensitive = true;
        let mut steps = HashMap::new();
        steps.insert("deploy".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("deploy", &mut ctx);
        assert!(matches!(result.decision, StepDecision::Prompt { .. }));
        assert!(result.reason.contains("sensitive"));
    }

    #[test]
    fn confirm_step_prompts() {
        let mut step = make_step("deploy", vec![]);
        step.behavior.confirm = true;
        let mut steps = HashMap::new();
        steps.insert("deploy".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("deploy", &mut ctx);
        assert!(matches!(result.decision, StepDecision::Prompt { .. }));
        assert!(result.reason.contains("confirmation"));
    }

    #[test]
    fn satisfied_step_auto_skips() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("build_output"), "").unwrap();

        let mut step = make_step("build", vec![]);
        step.execution.check = Some(crate::checks::Check::Presence {
            name: None,
            target: Some("build_output".to_string()),
            kind: Some(crate::checks::PresenceKind::File),
            command: None,
        });
        let mut steps = HashMap::new();
        steps.insert("build".to_string(), step);

        let mut snapshots = SnapshotStore::new(dir.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(dir.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = EngineContext {
            steps: &steps,
            project_root: dir.path(),
            interpolation: &context,
            snapshot_store: &mut snapshots,
            state: None,
            step_overrides: &HashMap::new(),
            force: &HashSet::new(),
            force_all: false,
            named_check_results: &HashMap::new(),
            satisfaction_cache: &mut cache,
            evaluated: HashMap::new(),
            failed_steps: &failed,
            blocked_steps: &EMPTY_BLOCKED,
            user_skipped_steps: &skipped,
            satisfied_steps: &satisfied,
            workflow_name: None,
            history: None,
            interactive: true,
            required_steps_block: None,
        };

        let result = evaluate_step("build", &mut ctx);
        assert!(matches!(
            result.decision,
            StepDecision::Skip {
                reason: SkipReason::AutoSatisfied
            }
        ));
    }

    #[test]
    fn cached_result_returned() {
        let mut steps = HashMap::new();
        steps.insert("build".to_string(), make_step("build", vec![]));

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        let result1 = evaluate_step("build", &mut ctx);
        assert_eq!(result1.decision, StepDecision::AutoRun);
        let result2 = evaluate_step("build", &mut ctx);
        assert_eq!(result2.decision, StepDecision::AutoRun);
    }

    #[test]
    fn skipped_unsatisfied_dependency_blocks() {
        let mut steps = HashMap::new();
        steps.insert("a".to_string(), make_step("a", vec![]));
        steps.insert("b".to_string(), make_step("b", vec!["a".to_string()]));

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let mut skipped = HashSet::new();
        skipped.insert("a".to_string());
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("b", &mut ctx);
        assert!(matches!(
            result.decision,
            StepDecision::Block {
                reason: BlockReason::DependencySkipped { .. }
            }
        ));
        if let StepDecision::Block {
            reason: BlockReason::DependencySkipped { dependency },
        } = &result.decision
        {
            assert_eq!(dependency, "a");
        } else {
            panic!("expected DependencySkipped with dependency name");
        }
    }

    #[test]
    fn skipped_satisfied_dependency_allows_proceed() {
        let mut steps = HashMap::new();
        steps.insert("a".to_string(), make_step("a", vec![]));
        steps.insert("b".to_string(), make_step("b", vec!["a".to_string()]));

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let mut skipped = HashSet::new();
        skipped.insert("a".to_string());
        let mut satisfied = HashSet::new();
        satisfied.insert("a".to_string());

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("b", &mut ctx);
        assert_eq!(result.decision, StepDecision::AutoRun);
    }

    #[test]
    fn unknown_step_blocks() {
        let steps = HashMap::new();

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("nonexistent", &mut ctx);
        assert!(matches!(result.decision, StepDecision::Block { .. }));
    }

    #[test]
    fn sensitive_takes_priority_over_confirm() {
        let mut step = make_step("deploy", vec![]);
        step.behavior.sensitive = true;
        step.behavior.confirm = true;
        let mut steps = HashMap::new();
        steps.insert("deploy".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("deploy", &mut ctx);
        assert!(result.reason.contains("sensitive"));
    }

    #[test]
    fn satisfied_via_history_with_prompt_on_rerun_prompts() {
        let mut step = make_step("build", vec![]);
        step.behavior.prompt_on_rerun = true;
        let mut steps = HashMap::new();
        steps.insert("build".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let project = tempfile::TempDir::new().unwrap();
        let results = results_with_a_pass("build", project.path(), &steps, temp.path());
        let tools = StepTools::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        ctx.history = Some(StepHistory {
            session: &results,
            tools: &tools,
        });

        let result = evaluate_step("build", &mut ctx);
        assert!(
            matches!(result.decision, StepDecision::Prompt { ref prompt_key } if prompt_key.starts_with("rerun_")),
            "expected Prompt(rerun_*), got {:?}",
            result.decision
        );
    }

    #[test]
    fn failing_check_overrides_recent_success_and_runs() {
        let mut step = make_step("build", vec![]);
        step.behavior.prompt_on_rerun = false;
        step.execution.check = Some(crate::checks::Check::Execution {
            name: None,
            command: "exit 1".to_string(),
            validation: Default::default(),
        });
        let mut steps = HashMap::new();
        steps.insert("build".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let project = tempfile::TempDir::new().unwrap();
        let results = results_with_a_pass("build", project.path(), &steps, temp.path());
        let tools = StepTools::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        ctx.history = Some(StepHistory {
            session: &results,
            tools: &tools,
        });
        let result = evaluate_step("build", &mut ctx);
        assert_eq!(
            result.decision,
            StepDecision::AutoRun,
            "a failing check must override execution history, got {:?}",
            result.decision
        );
    }

    #[test]
    fn satisfied_via_history_without_prompt_on_rerun_auto_skips() {
        let mut step = make_step("build", vec![]);
        step.behavior.prompt_on_rerun = false;
        let mut steps = HashMap::new();
        steps.insert("build".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let project = tempfile::TempDir::new().unwrap();
        let results = results_with_a_pass("build", project.path(), &steps, temp.path());
        let tools = StepTools::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        ctx.history = Some(StepHistory {
            session: &results,
            tools: &tools,
        });

        let result = evaluate_step("build", &mut ctx);
        assert!(matches!(
            result.decision,
            StepDecision::Skip {
                reason: SkipReason::AutoSatisfied
            }
        ));
    }

    #[test]
    fn auto_run_false_prompts_when_not_satisfied() {
        let mut step = make_step("install", vec![]);
        step.behavior.auto_run = false;
        let mut steps = HashMap::new();
        steps.insert("install".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("install", &mut ctx);
        assert!(
            matches!(result.decision, StepDecision::Prompt { ref prompt_key } if prompt_key.starts_with("autorun_")),
            "expected Prompt(autorun_*), got {:?}",
            result.decision
        );
    }

    #[test]
    fn auto_run_true_auto_runs_when_not_satisfied() {
        let mut step = make_step("install", vec![]);
        step.behavior.auto_run = true;
        let mut steps = HashMap::new();
        steps.insert("install".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("install", &mut ctx);
        assert!(
            matches!(result.decision, StepDecision::AutoRun),
            "expected AutoRun, got {:?}",
            result.decision
        );
    }

    #[test]
    fn sensitive_takes_priority_over_auto_run() {
        let mut step = make_step("deploy", vec![]);
        step.behavior.sensitive = true;
        step.behavior.auto_run = false;
        let mut steps = HashMap::new();
        steps.insert("deploy".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("deploy", &mut ctx);
        assert!(
            matches!(result.decision, StepDecision::Prompt { ref prompt_key } if prompt_key.starts_with("sensitive_")),
            "expected Prompt(sensitive_*), got {:?}",
            result.decision
        );
    }

    #[test]
    fn confirm_takes_priority_over_auto_run() {
        let mut step = make_step("deploy", vec![]);
        step.behavior.confirm = true;
        step.behavior.auto_run = false;
        let mut steps = HashMap::new();
        steps.insert("deploy".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );

        let result = evaluate_step("deploy", &mut ctx);
        assert!(
            matches!(result.decision, StepDecision::Prompt { ref prompt_key } if prompt_key.starts_with("confirm_")),
            "expected Prompt(confirm_*), got {:?}",
            result.decision
        );
    }

    #[test]
    fn auto_run_false_does_not_affect_satisfied_steps() {
        let mut step = make_step("build", vec![]);
        step.behavior.auto_run = false;
        step.behavior.prompt_on_rerun = false;
        let mut steps = HashMap::new();
        steps.insert("build".to_string(), step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let project = tempfile::TempDir::new().unwrap();
        let results = results_with_a_pass("build", project.path(), &steps, temp.path());
        let tools = StepTools::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        ctx.history = Some(StepHistory {
            session: &results,
            tools: &tools,
        });

        let result = evaluate_step("build", &mut ctx);
        assert!(
            matches!(
                result.decision,
                StepDecision::Skip {
                    reason: SkipReason::AutoSatisfied
                }
            ),
            "expected AutoSatisfied skip, got {:?}",
            result.decision
        );
    }

    #[test]
    fn change_precondition_passes_when_target_matches_baseline() {
        let dir = tempfile::TempDir::new().unwrap();
        let snap_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("lock.txt"), "v1").unwrap();

        let precondition = crate::checks::Check::Change {
            name: None,
            target: "lock.txt".to_string(),
            kind: crate::checks::ChangeKind::File,
            on_change: crate::checks::OnChange::Fail,
            require_step: None,
            baseline: crate::checks::BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: crate::checks::SizeLimit::default(),
            scope: crate::checks::SnapshotScope::Project,
        };

        let mut snapshots = SnapshotStore::new(snap_dir.path().to_path_buf());
        let context = InterpolationContext::new();
        {
            let mut recorder =
                CheckEvaluator::new(dir.path(), &context, &mut snapshots).with_step("deploy");
            recorder.record_run_baselines(&precondition);
        }

        let mut step = make_step("deploy", vec![]);
        step.execution.precondition = Some(precondition);
        let mut steps = HashMap::new();
        steps.insert("deploy".to_string(), step);

        let mut cache = SatisfactionCache::empty(snap_dir.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        ctx.project_root = dir.path();

        let result = evaluate_step("deploy", &mut ctx);
        assert_eq!(
            result.decision,
            StepDecision::AutoRun,
            "unchanged change-type precondition should pass, got {:?} ({})",
            result.decision,
            result.reason
        );
    }

    #[test]
    fn change_precondition_blocks_when_target_changed() {
        let dir = tempfile::TempDir::new().unwrap();
        let snap_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("lock.txt"), "v1").unwrap();

        let precondition = crate::checks::Check::Change {
            name: None,
            target: "lock.txt".to_string(),
            kind: crate::checks::ChangeKind::File,
            on_change: crate::checks::OnChange::Fail,
            require_step: None,
            baseline: crate::checks::BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: crate::checks::SizeLimit::default(),
            scope: crate::checks::SnapshotScope::Project,
        };

        let mut snapshots = SnapshotStore::new(snap_dir.path().to_path_buf());
        let context = InterpolationContext::new();
        {
            let mut recorder =
                CheckEvaluator::new(dir.path(), &context, &mut snapshots).with_step("deploy");
            recorder.record_run_baselines(&precondition);
        }

        std::fs::write(dir.path().join("lock.txt"), "v2").unwrap();

        let mut step = make_step("deploy", vec![]);
        step.execution.precondition = Some(precondition);
        let mut steps = HashMap::new();
        steps.insert("deploy".to_string(), step);

        let mut cache = SatisfactionCache::empty(snap_dir.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &skipped,
            &satisfied,
        );
        ctx.project_root = dir.path();

        let result = evaluate_step("deploy", &mut ctx);
        assert!(matches!(
            result.decision,
            StepDecision::Block {
                reason: BlockReason::PreconditionFailed { .. }
            }
        ));
        assert!(
            result.reason.contains("changed"),
            "expected changed failure reason rather than missing baseline, got: {}",
            result.reason
        );
    }

    #[test]
    fn change_precondition_with_named_snapshot_passes_and_blocks() {
        let dir = tempfile::TempDir::new().unwrap();
        let snap_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("schema.sql"), "CREATE TABLE a (id INT);").unwrap();

        let precondition = crate::checks::Check::Change {
            name: None,
            target: "schema.sql".to_string(),
            kind: crate::checks::ChangeKind::File,
            on_change: crate::checks::OnChange::Fail,
            require_step: None,
            baseline: crate::checks::BaselineConfig::EachRun,
            baseline_snapshot: Some("approved".to_string()),
            baseline_git: None,
            size_limit: crate::checks::SizeLimit::default(),
            scope: crate::checks::SnapshotScope::Project,
        };

        let initial_hash = crate::checks::change::hash_target(
            "schema.sql",
            &crate::checks::ChangeKind::File,
            dir.path(),
        )
        .unwrap();
        let mut snapshots = SnapshotStore::new(snap_dir.path().to_path_buf());
        let key = crate::snapshots::SnapshotKey::project("migrate", precondition.config_hash());
        snapshots.capture_named(&key, "approved", initial_hash, "schema.sql".to_string());

        let mut step = make_step("migrate", vec![]);
        step.execution.precondition = Some(precondition);
        let mut steps = HashMap::new();
        steps.insert("migrate".to_string(), step);

        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(snap_dir.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        {
            let mut ctx = make_context(
                &steps,
                &mut snapshots,
                &context,
                &mut cache,
                &failed,
                &skipped,
                &satisfied,
            );
            ctx.project_root = dir.path();

            let result = evaluate_step("migrate", &mut ctx);
            assert_eq!(result.decision, StepDecision::AutoRun);
        }

        std::fs::write(dir.path().join("schema.sql"), "DROP TABLE a;").unwrap();

        {
            let mut ctx = make_context(
                &steps,
                &mut snapshots,
                &context,
                &mut cache,
                &failed,
                &skipped,
                &satisfied,
            );
            ctx.project_root = dir.path();

            let result = evaluate_step("migrate", &mut ctx);
            assert!(matches!(
                result.decision,
                StepDecision::Block {
                    reason: BlockReason::PreconditionFailed { .. }
                }
            ));
            assert!(result.reason.contains("changed"));
        }
    }

    #[test]
    fn change_check_each_run_baseline_passes_unchanged_and_fails_changed() {
        let dir = tempfile::TempDir::new().unwrap();
        let snap_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("Cargo.lock"), "version = 1").unwrap();

        let check = crate::checks::Check::Change {
            name: None,
            target: "Cargo.lock".to_string(),
            kind: crate::checks::ChangeKind::File,
            on_change: crate::checks::OnChange::Proceed,
            require_step: None,
            baseline: crate::checks::BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: crate::checks::SizeLimit::default(),
            scope: crate::checks::SnapshotScope::Project,
        };

        let mut snapshots = SnapshotStore::new(snap_dir.path().to_path_buf());
        let context = InterpolationContext::new();
        {
            let mut recorder =
                CheckEvaluator::new(dir.path(), &context, &mut snapshots).with_step("test");
            recorder.record_run_baselines(&check);
        }

        let mut step = make_step("test", vec![]);
        step.execution.check = Some(check);
        step.behavior.rerun_window = Some("0".parse().unwrap());
        let mut steps = HashMap::new();
        steps.insert("test".to_string(), step);

        let mut cache = SatisfactionCache::empty(snap_dir.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        {
            let mut ctx = make_context(
                &steps,
                &mut snapshots,
                &context,
                &mut cache,
                &failed,
                &skipped,
                &satisfied,
            );
            ctx.project_root = dir.path();

            let result = evaluate_step("test", &mut ctx);
            assert!(
                matches!(
                    result.decision,
                    StepDecision::Skip {
                        reason: SkipReason::AutoSatisfied
                    }
                ),
                "expected AutoSatisfied skip when target is unchanged, got {:?}",
                result.decision
            );
            assert_eq!(
                result.satisfaction.as_ref().unwrap().source,
                crate::state::satisfaction::SatisfactionSource::ChangeCheck
            );
        }

        std::fs::write(dir.path().join("Cargo.lock"), "version = 2").unwrap();

        {
            let mut ctx = make_context(
                &steps,
                &mut snapshots,
                &context,
                &mut cache,
                &failed,
                &skipped,
                &satisfied,
            );
            ctx.project_root = dir.path();

            let result = evaluate_step("test", &mut ctx);
            assert_eq!(result.decision, StepDecision::AutoRun);
            assert_eq!(
                result.satisfaction.as_ref().unwrap().source,
                crate::state::satisfaction::SatisfactionSource::ChangeCheck
            );
        }
    }

    #[test]
    fn change_check_first_run_baseline_passes_unchanged_and_fails_changed() {
        let dir = tempfile::TempDir::new().unwrap();
        let snap_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("Cargo.lock"), "version = 1").unwrap();

        let check = crate::checks::Check::Change {
            name: None,
            target: "Cargo.lock".to_string(),
            kind: crate::checks::ChangeKind::File,
            on_change: crate::checks::OnChange::Proceed,
            require_step: None,
            baseline: crate::checks::BaselineConfig::FirstRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: crate::checks::SizeLimit::default(),
            scope: crate::checks::SnapshotScope::Project,
        };

        let mut snapshots = SnapshotStore::new(snap_dir.path().to_path_buf());
        let context = InterpolationContext::new();
        {
            let mut recorder =
                CheckEvaluator::new(dir.path(), &context, &mut snapshots).with_step("test");
            recorder.record_run_baselines(&check);
        }

        let mut step = make_step("test", vec![]);
        step.execution.check = Some(check);
        step.behavior.rerun_window = Some("0".parse().unwrap());
        let mut steps = HashMap::new();
        steps.insert("test".to_string(), step);

        let mut cache = SatisfactionCache::empty(snap_dir.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let skipped = HashSet::new();
        let satisfied = HashSet::new();

        {
            let mut ctx = make_context(
                &steps,
                &mut snapshots,
                &context,
                &mut cache,
                &failed,
                &skipped,
                &satisfied,
            );
            ctx.project_root = dir.path();

            let result = evaluate_step("test", &mut ctx);
            assert!(
                matches!(
                    result.decision,
                    StepDecision::Skip {
                        reason: SkipReason::AutoSatisfied
                    }
                ),
                "expected AutoSatisfied skip when target matches first_run baseline, got {:?}",
                result.decision
            );
            assert_eq!(
                result.satisfaction.as_ref().unwrap().source,
                crate::state::satisfaction::SatisfactionSource::ChangeCheck
            );
        }

        std::fs::write(dir.path().join("Cargo.lock"), "version = 2").unwrap();

        {
            let mut ctx = make_context(
                &steps,
                &mut snapshots,
                &context,
                &mut cache,
                &failed,
                &skipped,
                &satisfied,
            );
            ctx.project_root = dir.path();

            let result = evaluate_step("test", &mut ctx);
            assert_eq!(result.decision, StepDecision::AutoRun);
            assert_eq!(
                result.satisfaction.as_ref().unwrap().source,
                crate::state::satisfaction::SatisfactionSource::ChangeCheck
            );
        }
    }

    #[test]
    fn requires_passed_blocks_even_with_force_and_user_skipped_dep() {
        let mut steps = HashMap::new();
        let mut test_step = make_step("test", vec!["lint".to_string()]);
        test_step.behavior.force = true;
        steps.insert("lint".to_string(), make_step("lint", vec![]));
        steps.insert("test".to_string(), test_step);

        let temp = tempfile::TempDir::new().unwrap();
        let mut snapshots = SnapshotStore::new(temp.path().to_path_buf());
        let context = InterpolationContext::new();
        let mut cache = SatisfactionCache::empty(temp.path().join("satisfaction.json"));
        let failed = HashSet::new();
        let mut user_skipped = HashSet::new();
        user_skipped.insert("lint".to_string());
        let satisfied = HashSet::new();
        let mut force = HashSet::new();
        force.insert("test".to_string());

        let block = RequiredStepsBlock {
            unmet: ["lint", "review"]
                .map(|step| UnmetStep {
                    step: step.to_string(),
                    cause: "failed in this run".to_string(),
                })
                .to_vec(),
            advice: None,
        };

        let mut ctx = make_context(
            &steps,
            &mut snapshots,
            &context,
            &mut cache,
            &failed,
            &user_skipped,
            &satisfied,
        );
        ctx.force = &force;
        ctx.force_all = true;
        ctx.required_steps_block = Some(&block);

        let result = evaluate_step("test", &mut ctx);
        assert_eq!(
            result.decision,
            StepDecision::Block {
                reason: BlockReason::RequiredStepsNotPassed(block.clone()),
            }
        );
        assert!(result.reason.contains("'lint'"));
        assert!(result.reason.contains("'review'"));
    }
}
