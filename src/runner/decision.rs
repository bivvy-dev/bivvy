//! Step decision logic for workflow execution.
//!
//! This module contains types and helpers for deciding what to do with a step
//! before execution: run it, skip it, block it, or prompt the user.

use std::collections::HashSet;
use std::time::Duration;

use crate::config::requires_passed::unique_step_names;
use crate::config::run_slots::SlotWeight;
use crate::config::schema::StepOverride;
use crate::requirements::prerequisite::{describe_unmet, PrerequisiteFailure, UnmetRequirement};
use crate::steps::ResolvedStep;

use super::required_steps::RequiredStepsBlock;

/// Resolved per-step execution overrides from a workflow override entry.
pub(super) struct StepExecOverrides {
    pub run_lock: Option<bool>,
    pub timeout: Option<Option<Duration>>,
    pub no_output_timeout: Option<Option<Duration>>,
    pub slot_weight: Option<SlotWeight>,
}

/// Extract run-lock, timeout, and slot-weight overrides from an optional workflow [`StepOverride`].
pub(super) fn resolve_step_exec_overrides(
    step_override: Option<&StepOverride>,
) -> StepExecOverrides {
    StepExecOverrides {
        run_lock: step_override.and_then(|o| o.run_lock),
        timeout: step_override
            .and_then(|o| o.timeout.as_ref())
            .map(|tv| crate::steps::resolved::resolve_timeout(Some(tv))),
        no_output_timeout: step_override
            .and_then(|o| o.no_output_timeout.as_ref())
            .map(|tv| crate::steps::resolved::resolve_timeout(Some(tv))),
        slot_weight: step_override.and_then(|o| o.slot_weight),
    }
}

/// What to do with a step before execution.
///
/// Produced by the pre-step evaluation phase. The orchestrator acts on this
/// decision — running, skipping, prompting, or blocking the step accordingly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepDecision {
    /// Execute the step (user explicitly requested, e.g. via prompt response).
    Run,
    /// Auto-run the step without prompting. The decision engine determined the
    /// step is not satisfied and should execute.
    AutoRun,
    /// Auto-skip the step without prompting.
    Skip { reason: SkipReason },
    /// Ask the user whether to run/skip/re-run.
    Prompt { prompt_key: String },
    /// The step cannot proceed — a hard stop.
    Block { reason: BlockReason },
}

/// Why a step was blocked and cannot proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockReason {
    /// A dependency of this step failed.
    DependencyFailed { dependency: String },
    /// A dependency of this step was skipped by the user and is not satisfied.
    DependencySkipped { dependency: String },
    /// A precondition check failed.
    PreconditionFailed { description: String },
    /// A dependency was skipped and its `satisfied_when` conditions failed.
    DependencyUnsatisfied { dependency: String },
    /// One or more steps named in `requires_passed` have not passed on their current inputs.
    RequiredStepsNotPassed(RequiredStepsBlock),
    /// A tool or service the step needs is not available.
    RequirementNotMet {
        /// The name of the requirement.
        requirement: String,
        /// Why it is not available.
        failure: PrerequisiteFailure,
        /// How the user can provide it.
        hint: Option<String>,
        /// Everything else the step needs that is not available either.
        also_unmet: Vec<UnmetRequirement>,
    },
}

impl BlockReason {
    /// User-facing message for the block reason, naming the specific
    /// dependency or precondition that caused the block.
    pub fn message(&self) -> String {
        match self {
            BlockReason::DependencyFailed { dependency } => {
                format!("Blocked (dependency '{}' failed)", dependency)
            }
            BlockReason::DependencySkipped { dependency } => {
                format!("Skipped (dependency '{}' skipped)", dependency)
            }
            BlockReason::PreconditionFailed { description } => {
                format!("Blocked (precondition failed: {})", description)
            }
            BlockReason::DependencyUnsatisfied { dependency } => {
                format!("Blocked (dependency '{}' not satisfied)", dependency)
            }
            BlockReason::RequiredStepsNotPassed(block) => block.message(),
            BlockReason::RequirementNotMet {
                requirement,
                failure,
                hint,
                also_unmet,
            } => {
                let first = UnmetRequirement {
                    requirement: requirement.clone(),
                    failure: *failure,
                    hint: hint.clone(),
                };
                describe_unmet(std::iter::once(&first).chain(also_unmet))
            }
        }
    }
}

/// Why a step was skipped without execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// The step's completed check passed (work already done).
    CheckPassed,
    /// The step's `satisfied_when` conditions all passed (purpose already fulfilled).
    Satisfied,
    /// The decision engine auto-determined that the step is satisfied
    /// (via computed satisfaction: checks, rerun window, or explicit conditions).
    AutoSatisfied,
    /// The user declined to run the step.
    UserDeclined,
    /// The user declined a sensitive step.
    SensitiveDeclined,
    /// `prompt_on_rerun` is set for a recently run step and nobody can be asked.
    /// The step is not satisfied.
    PromptPolicy,
}

impl SkipReason {
    /// User-facing message for the skip reason.
    pub fn message(&self) -> &'static str {
        match self {
            SkipReason::CheckPassed => "Already complete",
            SkipReason::Satisfied => "Already satisfied",
            SkipReason::AutoSatisfied => "Already satisfied",
            SkipReason::UserDeclined => "Skipped",
            SkipReason::SensitiveDeclined => "Skipped (declined sensitive step)",
            SkipReason::PromptPolicy => {
                "prompt_on_rerun is set and nobody can be asked, so the step was not run again"
            }
        }
    }
}

/// Check if a step is blocked by a failed dependency.
pub fn blocked_by_failure(step: &ResolvedStep, failed_steps: &HashSet<String>) -> bool {
    step.depends_on.iter().any(|dep| failed_steps.contains(dep))
}

/// Check if a step should be auto-skipped due to a user-skipped dependency.
///
/// A user-skipped dependency only blocks dependents if it is NOT satisfied.
/// If the skipped dependency's `satisfied_when` conditions passed, dependents
/// can proceed — the step's purpose is already fulfilled.
pub fn blocked_by_user_skip(
    step: &ResolvedStep,
    user_skipped: &HashSet<String>,
    satisfied_steps: &HashSet<String>,
) -> bool {
    step.depends_on
        .iter()
        .any(|dep| user_skipped.contains(dep) && !satisfied_steps.contains(dep))
}

/// Resolve the effective `auto_run` value for a step, considering
/// step-level overrides from workflow environments.
pub fn effective_auto_run(
    step: &ResolvedStep,
    step_name: &str,
    step_overrides: &std::collections::HashMap<String, StepOverride>,
) -> bool {
    step_overrides
        .get(step_name)
        .and_then(|o| o.auto_run)
        .unwrap_or(step.behavior.auto_run)
}

/// Resolve the effective `prompt_on_rerun` value for a step, considering
/// step-level overrides from workflow environments.
pub fn effective_prompt_on_rerun(
    step: &ResolvedStep,
    step_name: &str,
    step_overrides: &std::collections::HashMap<String, StepOverride>,
) -> bool {
    step_overrides
        .get(step_name)
        .and_then(|o| o.prompt_on_rerun)
        .unwrap_or(step.behavior.prompt_on_rerun)
}

/// Resolve the rerun window the user set for a step, or `None` when it has the default one.
///
/// A workflow override wins over the step's own setting. An override that cannot be
/// read is ignored.
pub fn effective_set_rerun_window(
    step: &ResolvedStep,
    step_name: &str,
    step_overrides: &std::collections::HashMap<String, StepOverride>,
) -> Option<crate::runner::RerunWindow> {
    step_overrides
        .get(step_name)
        .and_then(|step_override| step_override.rerun_window.as_deref())
        .and_then(|window| window.parse().ok())
        .or_else(|| step.behavior.rerun_window.clone())
}

/// Resolve the effective `after_always` value for a step.
///
/// Precedence from highest to lowest:
/// 1. Workflow per-step override (`workflows.<name>.overrides.<step>.after_always`)
/// 2. Step-level setting (`steps.<name>.after_always`, including active environment override)
/// 3. Workflow default (`workflows.<name>.settings.after_always` of the workflow that lists the step)
/// 4. Global default (`settings.defaults.after_always`, default `false`)
pub fn effective_after_always(
    step: &ResolvedStep,
    step_name: &str,
    step_overrides: &std::collections::HashMap<String, StepOverride>,
    workflow_default: Option<bool>,
    global_default: bool,
) -> bool {
    step_overrides
        .get(step_name)
        .and_then(|o| o.after_always)
        .or(step.hooks.after_always)
        .or(workflow_default)
        .unwrap_or(global_default)
}

/// Resolve the steps a step needs to have passed, honoring workflow overrides.
pub fn effective_requires_passed(
    step: &ResolvedStep,
    step_name: &str,
    step_overrides: &std::collections::HashMap<String, StepOverride>,
) -> Vec<String> {
    step_overrides
        .get(step_name)
        .and_then(|o| o.requires_passed.as_ref())
        .map(|names| unique_step_names(names))
        .unwrap_or_else(|| step.execution.requires_passed.clone())
}

/// Resolve whether recorded results may decide that a step does not run.
///
/// `fresh` (the `--fresh` flag) turns this off regardless of any setting. Otherwise,
/// precedence from highest to lowest:
/// 1. Workflow per-step override (`workflows.<name>.overrides.<step>.reuse_recorded_result`)
/// 2. Step-level setting (`steps.<name>.reuse_recorded_result`, including active environment override)
/// 3. Global default (`settings.defaults.reuse_recorded_result`, on when unset)
pub fn recorded_results_allowed(
    step: &ResolvedStep,
    step_overrides: &std::collections::HashMap<String, StepOverride>,
    global_default: Option<bool>,
    fresh: bool,
) -> bool {
    let is_on = step_overrides
        .get(&step.name)
        .and_then(|step_override| step_override.reuse_recorded_result)
        .or(step.behavior.reuse_recorded_result)
        .or(global_default)
        .unwrap_or(true);
    is_on && !fresh
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::required_steps::UnmetStep;
    use crate::steps::{
        ResolvedBehavior, ResolvedEnvironmentVars, ResolvedExecution, ResolvedHooks,
        ResolvedOutput, ResolvedScoping, ResolvedStep,
    };
    use std::collections::HashMap;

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

    #[test]
    fn blocked_by_failure_when_dep_failed() {
        let step = make_step("b", vec!["a".to_string()]);
        let mut failed = HashSet::new();
        failed.insert("a".to_string());
        assert!(blocked_by_failure(&step, &failed));
    }

    #[test]
    fn not_blocked_when_dep_succeeded() {
        let step = make_step("b", vec!["a".to_string()]);
        let failed = HashSet::new();
        assert!(!blocked_by_failure(&step, &failed));
    }

    #[test]
    fn blocked_by_user_skip_when_dep_skipped_and_unsatisfied() {
        let step = make_step("b", vec!["a".to_string()]);
        let mut skipped = HashSet::new();
        skipped.insert("a".to_string());
        let satisfied = HashSet::new();
        assert!(blocked_by_user_skip(&step, &skipped, &satisfied));
    }

    #[test]
    fn not_blocked_when_dep_skipped_but_satisfied() {
        let step = make_step("b", vec!["a".to_string()]);
        let mut skipped = HashSet::new();
        skipped.insert("a".to_string());
        let mut satisfied = HashSet::new();
        satisfied.insert("a".to_string());
        assert!(!blocked_by_user_skip(&step, &skipped, &satisfied));
    }

    #[test]
    fn not_blocked_when_dep_not_skipped() {
        let step = make_step("b", vec!["a".to_string()]);
        let skipped = HashSet::new();
        let satisfied = HashSet::new();
        assert!(!blocked_by_user_skip(&step, &skipped, &satisfied));
    }

    #[test]
    fn effective_auto_run_uses_step_default() {
        let step = make_step("a", vec![]);
        let overrides = HashMap::new();
        assert!(effective_auto_run(&step, "a", &overrides));
    }

    #[test]
    fn effective_auto_run_override_takes_precedence() {
        let step = make_step("a", vec![]);
        let mut overrides = HashMap::new();
        overrides.insert(
            "a".to_string(),
            StepOverride {
                auto_run: Some(false),
                ..Default::default()
            },
        );
        assert!(!effective_auto_run(&step, "a", &overrides));
    }

    #[test]
    fn effective_auto_run_step_false_no_override() {
        let mut step = make_step("a", vec![]);
        step.behavior.auto_run = false;
        let overrides = HashMap::new();
        assert!(!effective_auto_run(&step, "a", &overrides));
    }

    #[test]
    fn effective_auto_run_step_false_override_true() {
        let mut step = make_step("a", vec![]);
        step.behavior.auto_run = false;
        let mut overrides = HashMap::new();
        overrides.insert(
            "a".to_string(),
            StepOverride {
                auto_run: Some(true),
                ..Default::default()
            },
        );
        assert!(effective_auto_run(&step, "a", &overrides));
    }

    #[test]
    fn effective_prompt_uses_step_default() {
        let step = make_step("a", vec![]);
        let overrides = HashMap::new();
        assert!(!effective_prompt_on_rerun(&step, "a", &overrides));
    }

    #[test]
    fn effective_prompt_override_takes_precedence() {
        let step = make_step("a", vec![]);
        let mut overrides = HashMap::new();
        overrides.insert(
            "a".to_string(),
            StepOverride {
                prompt_on_rerun: Some(false),
                ..Default::default()
            },
        );
        assert!(!effective_prompt_on_rerun(&step, "a", &overrides));
    }

    #[test]
    fn skip_reason_messages() {
        assert_eq!(SkipReason::CheckPassed.message(), "Already complete");
        assert_eq!(SkipReason::Satisfied.message(), "Already satisfied");
        assert_eq!(SkipReason::AutoSatisfied.message(), "Already satisfied");
        assert_eq!(SkipReason::UserDeclined.message(), "Skipped");
        assert_eq!(
            SkipReason::SensitiveDeclined.message(),
            "Skipped (declined sensitive step)"
        );
    }

    #[test]
    fn unmet_requirements_are_all_named() {
        let reason = BlockReason::RequirementNotMet {
            requirement: "ruby".to_string(),
            failure: PrerequisiteFailure::Declined,
            hint: Some("Use mise".to_string()),
            also_unmet: vec![UnmetRequirement {
                requirement: "redis".to_string(),
                failure: PrerequisiteFailure::ServiceNotRunning,
                hint: None,
            }],
        };

        assert_eq!(
            reason.message(),
            "Blocked (ruby is missing: you declined the install; redis is not running). Next: Use mise, then run bivvy again. Also: start redis, then run bivvy again"
        );
    }

    #[test]
    fn block_reason_messages() {
        assert_eq!(
            BlockReason::DependencyFailed {
                dependency: "build".to_string()
            }
            .message(),
            "Blocked (dependency 'build' failed)"
        );
        assert_eq!(
            BlockReason::DependencySkipped {
                dependency: "build".to_string()
            }
            .message(),
            "Skipped (dependency 'build' skipped)"
        );
        assert_eq!(
            BlockReason::PreconditionFailed {
                description: "git branch is main".to_string()
            }
            .message(),
            "Blocked (precondition failed: git branch is main)"
        );
        assert_eq!(
            BlockReason::DependencyUnsatisfied {
                dependency: "build".to_string()
            }
            .message(),
            "Blocked (dependency 'build' not satisfied)"
        );
    }

    #[test]
    fn blocked_by_user_skip_multiple_deps_one_satisfied() {
        let step = make_step("c", vec!["a".to_string(), "b".to_string()]);
        let mut skipped = HashSet::new();
        skipped.insert("a".to_string());
        skipped.insert("b".to_string());
        let mut satisfied = HashSet::new();
        satisfied.insert("a".to_string());
        assert!(blocked_by_user_skip(&step, &skipped, &satisfied));
    }

    #[test]
    fn not_blocked_when_all_skipped_deps_satisfied() {
        let step = make_step("c", vec!["a".to_string(), "b".to_string()]);
        let mut skipped = HashSet::new();
        skipped.insert("a".to_string());
        skipped.insert("b".to_string());
        let mut satisfied = HashSet::new();
        satisfied.insert("a".to_string());
        satisfied.insert("b".to_string());
        assert!(!blocked_by_user_skip(&step, &skipped, &satisfied));
    }

    #[test]
    fn step_decision_variants() {
        let run = StepDecision::Run;
        assert_eq!(run, StepDecision::Run);

        let auto_run = StepDecision::AutoRun;
        assert_eq!(auto_run, StepDecision::AutoRun);

        let skip = StepDecision::Skip {
            reason: SkipReason::CheckPassed,
        };
        assert!(matches!(skip, StepDecision::Skip { .. }));

        let auto_satisfied = StepDecision::Skip {
            reason: SkipReason::AutoSatisfied,
        };
        assert!(matches!(
            auto_satisfied,
            StepDecision::Skip {
                reason: SkipReason::AutoSatisfied
            }
        ));

        let prompt = StepDecision::Prompt {
            prompt_key: "rerun_install".to_string(),
        };
        assert!(matches!(prompt, StepDecision::Prompt { .. }));

        let block = StepDecision::Block {
            reason: BlockReason::DependencyFailed {
                dependency: "a".to_string(),
            },
        };
        assert!(matches!(block, StepDecision::Block { .. }));
    }

    #[test]
    fn effective_after_always_respects_precedence_chain() {
        let mut step = make_step("build", vec![]);
        let mut overrides = HashMap::new();

        assert!(!effective_after_always(
            &step, "build", &overrides, None, false
        ));
        assert!(effective_after_always(
            &step, "build", &overrides, None, true
        ));
        assert!(effective_after_always(
            &step,
            "build",
            &overrides,
            Some(true),
            false
        ));
        assert!(!effective_after_always(
            &step,
            "build",
            &overrides,
            Some(false),
            true
        ));

        step.hooks.after_always = Some(false);
        assert!(!effective_after_always(
            &step,
            "build",
            &overrides,
            Some(true),
            true
        ));

        step.hooks.after_always = Some(true);
        assert!(effective_after_always(
            &step,
            "build",
            &overrides,
            Some(false),
            false
        ));

        overrides.insert(
            "build".to_string(),
            StepOverride {
                after_always: Some(false),
                ..Default::default()
            },
        );
        assert!(!effective_after_always(
            &step,
            "build",
            &overrides,
            Some(true),
            true
        ));
    }

    #[test]
    fn resolve_step_exec_overrides_extracts_slot_weight() {
        use crate::config::{SlotWeight, SlotWeightKeyword};

        let none = resolve_step_exec_overrides(None);
        assert_eq!(none.slot_weight, None);

        let default_ov = StepOverride::default();
        let unset = resolve_step_exec_overrides(Some(&default_ov));
        assert_eq!(unset.slot_weight, None);

        let weighted_ov = StepOverride {
            slot_weight: Some(SlotWeight::Keyword(SlotWeightKeyword::All)),
            ..Default::default()
        };
        let extracted = resolve_step_exec_overrides(Some(&weighted_ov));
        assert_eq!(
            extracted.slot_weight,
            Some(SlotWeight::Keyword(SlotWeightKeyword::All))
        );
    }

    #[test]
    fn required_steps_not_passed_message_explains_every_step_and_ends_with_the_advice() {
        let unmet = |step: &str, cause: &str| UnmetStep {
            step: step.to_string(),
            cause: cause.to_string(),
        };
        let mut block = RequiredStepsBlock {
            unmet: vec![unmet("lint", "failed in this run")],
            advice: None,
        };
        let message = |block: &RequiredStepsBlock| {
            BlockReason::RequiredStepsNotPassed(block.clone()).message()
        };
        assert_eq!(
            message(&block),
            "Blocked (required step 'lint' failed in this run)"
        );

        block
            .unmet
            .push(unmet("review", "was cancelled in this run"));
        block.advice = Some("run them with: bivvy run --only lint,review".to_string());
        assert_eq!(
            message(&block),
            "Blocked (required step 'lint' failed in this run. Required step 'review' was cancelled in this run; run them with: bivvy run --only lint,review)"
        );
    }

    #[test]
    fn effective_requires_passed_and_reuse_recorded_result_precedence() {
        let mut step = make_step("test", vec![]);
        step.execution.requires_passed = vec!["lint".to_string()];
        let mut overrides = HashMap::new();

        let base_rp = effective_requires_passed(&step, "test", &overrides);
        assert_eq!(base_rp, vec!["lint"]);

        assert!(recorded_results_allowed(&step, &overrides, None, false));
        assert!(!recorded_results_allowed(
            &step,
            &overrides,
            Some(false),
            false
        ));

        step.behavior.reuse_recorded_result = Some(true);
        assert!(recorded_results_allowed(
            &step,
            &overrides,
            Some(false),
            false
        ));

        overrides.insert(
            "test".to_string(),
            StepOverride {
                requires_passed: Some(vec!["review".to_string()]),
                reuse_recorded_result: Some(false),
                ..Default::default()
            },
        );
        let ov_rp = effective_requires_passed(&step, "test", &overrides);
        assert_eq!(ov_rp, vec!["review"]);
        assert!(!recorded_results_allowed(
            &step,
            &overrides,
            Some(true),
            false
        ));
    }

    #[test]
    fn fresh_disables_recorded_result_reuse_over_every_setting() {
        let mut step = make_step("test", vec![]);
        step.behavior.reuse_recorded_result = Some(true);
        let mut overrides = HashMap::new();
        overrides.insert(
            "test".to_string(),
            StepOverride {
                reuse_recorded_result: Some(true),
                ..Default::default()
            },
        );

        assert!(!recorded_results_allowed(
            &step,
            &overrides,
            Some(true),
            true
        ));
        assert!(!recorded_results_allowed(
            &step,
            &HashMap::new(),
            None,
            true
        ));
        assert!(recorded_results_allowed(
            &step,
            &overrides,
            Some(true),
            false
        ));
    }

    fn window(text: &str) -> Option<crate::runner::RerunWindow> {
        Some(text.parse().unwrap())
    }

    fn step_from(yaml: &str) -> ResolvedStep {
        let config: crate::config::StepConfig = serde_yaml::from_str(yaml).unwrap();
        ResolvedStep::from_config("lint", &config, Some("ci"))
    }

    fn override_window(text: &str) -> std::collections::HashMap<String, StepOverride> {
        let step_override = StepOverride {
            rerun_window: Some(text.to_string()),
            ..Default::default()
        };
        std::collections::HashMap::from([("lint".to_string(), step_override)])
    }

    #[test]
    fn default_rerun_window_is_not_a_set_one() {
        let step = step_from("command: git status");

        assert_eq!(
            effective_set_rerun_window(&step, "lint", &Default::default()),
            None
        );
    }

    #[test]
    fn window_set_to_the_default_length_is_a_set_one() {
        let step = step_from("command: git status\nrerun_window: 4h");

        assert_eq!(
            effective_set_rerun_window(&step, "lint", &Default::default()),
            window("4h")
        );
    }

    #[test]
    fn set_rerun_window_comes_from_the_override_then_the_environment_then_the_step() {
        let step = step_from(
            "command: git status\nrerun_window: 1h\nenvironments: {ci: {rerun_window: 2h}}",
        );

        assert_eq!(
            effective_set_rerun_window(&step, "lint", &Default::default()),
            window("2h")
        );
        assert_eq!(
            effective_set_rerun_window(&step, "lint", &override_window("never")),
            window("never")
        );
        assert_eq!(
            effective_set_rerun_window(&step, "lint", &override_window("soon")),
            window("2h")
        );
    }
}
