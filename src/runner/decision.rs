//! Step decision logic for workflow execution.
//!
//! This module contains types and helpers for deciding what to do with a step
//! before execution: run it, skip it, block it, or prompt the user.

use std::collections::HashSet;
use std::time::Duration;

use crate::config::run_slots::SlotWeight;
use crate::config::schema::StepOverride;
use crate::config::state::ResolvedRequiresPassed;
use crate::steps::ResolvedStep;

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
    RequiredStepsNotPassed {
        missing_steps: Vec<String>,
        detail: Option<String>,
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
            BlockReason::RequiredStepsNotPassed {
                missing_steps,
                detail,
            } => format_required_steps_block_message(missing_steps, detail.as_deref()),
        }
    }
}

/// Format the user-facing refusal message for missing `requires_passed` steps.
pub fn format_required_steps_block_message(
    missing_steps: &[String],
    detail: Option<&str>,
) -> String {
    let quoted: Vec<String> = missing_steps.iter().map(|s| format!("'{s}'")).collect();
    let base = match quoted.as_slice() {
        [] => "required steps have not passed on current inputs".to_string(),
        [single] => format!("required step {single} has not passed on current inputs"),
        many => format!(
            "required steps {} have not passed on current inputs",
            many.join(", ")
        ),
    };
    match detail {
        Some(extra) if !extra.is_empty() => format!("Blocked ({base}: {extra})"),
        _ => format!("Blocked ({base})"),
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
    /// A requirement gap could not be resolved.
    RequirementNotMet,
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
            SkipReason::RequirementNotMet => "Skipped (requirement not met)",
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

/// Resolve the effective `after_always` value for a step.
///
/// Precedence from highest to lowest:
/// 1. Workflow per-step override (`workflows.<name>.overrides.<step>.after_always`)
/// 2. Step-level setting (`steps.<name>.after_always`, including active environment override)
/// 3. Workflow default (`workflows.<name>.settings.after_always`, outermost explicit value)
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

/// Resolve the effective `requires_passed` gate for a step, honoring workflow overrides.
pub fn effective_requires_passed(
    step: &ResolvedStep,
    step_name: &str,
    step_overrides: &std::collections::HashMap<String, StepOverride>,
) -> ResolvedRequiresPassed {
    step_overrides
        .get(step_name)
        .and_then(|o| o.requires_passed.as_ref())
        .map(|rp| rp.resolve())
        .unwrap_or_else(|| step.execution.requires_passed.clone())
}

/// Whether a step may return its recorded tree-keyed result instead of running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedResultReuse {
    /// The recorded result may be reused.
    Allowed,
    /// Reuse is turned off by `reuse_recorded_result: false` or the storage mode default.
    DisabledByConfig,
    /// Reuse is turned off for this run by `--fresh`.
    DisabledByFresh,
}

impl RecordedResultReuse {
    /// Explanation for running the step when reuse is turned off, or `None` when reuse is allowed.
    pub fn disabled_reason(self) -> Option<&'static str> {
        match self {
            Self::Allowed => None,
            Self::DisabledByConfig => Some("recorded result reuse disabled; running step"),
            Self::DisabledByFresh => {
                Some("--fresh given; ignoring recorded results and running step")
            }
        }
    }
}

/// Resolve whether a step may return a recorded tree-keyed passing result without re-running.
///
/// `fresh` (the `--fresh` flag) turns reuse off regardless of any setting. Otherwise,
/// precedence from highest to lowest:
/// 1. Workflow per-step override (`workflows.<name>.overrides.<step>.reuse_recorded_result`)
/// 2. Step-level setting (`steps.<name>.reuse_recorded_result`, including active environment override)
/// 3. Global default (`settings.defaults.reuse_recorded_result`)
/// 4. Storage mode default (allowed when `settings.state.mode` is `tree`, disabled otherwise)
pub fn effective_recorded_result_reuse(
    step: &ResolvedStep,
    step_name: &str,
    step_overrides: &std::collections::HashMap<String, StepOverride>,
    global_default: Option<bool>,
    tree_mode: bool,
    fresh: bool,
) -> RecordedResultReuse {
    if fresh {
        return RecordedResultReuse::DisabledByFresh;
    }
    let reuse_enabled = step_overrides
        .get(step_name)
        .and_then(|o| o.reuse_recorded_result)
        .or(step.behavior.reuse_recorded_result)
        .or(global_default)
        .unwrap_or(tree_mode);
    if reuse_enabled {
        RecordedResultReuse::Allowed
    } else {
        RecordedResultReuse::DisabledByConfig
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(
            SkipReason::RequirementNotMet.message(),
            "Skipped (requirement not met)"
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
    fn required_steps_not_passed_block_reason_formats_single_multiple_and_detail() {
        let single = BlockReason::RequiredStepsNotPassed {
            missing_steps: vec!["lint".to_string()],
            detail: None,
        };
        assert_eq!(
            single.message(),
            "Blocked (required step 'lint' has not passed on current inputs)"
        );

        let multiple = BlockReason::RequiredStepsNotPassed {
            missing_steps: vec!["lint".to_string(), "review".to_string()],
            detail: None,
        };
        assert_eq!(
            multiple.message(),
            "Blocked (required steps 'lint', 'review' have not passed on current inputs)"
        );

        let with_detail = BlockReason::RequiredStepsNotPassed {
            missing_steps: vec!["lint".to_string()],
            detail: Some("tree-keyed state is not enabled".to_string()),
        };
        assert_eq!(
            with_detail.message(),
            "Blocked (required step 'lint' has not passed on current inputs: tree-keyed state is not enabled)"
        );
    }

    #[test]
    fn effective_requires_passed_and_reuse_recorded_result_precedence() {
        use crate::config::{RequiresPassedConfig, RequiresPassedSpec};

        let mut step = make_step("test", vec![]);
        step.execution.requires_passed = ResolvedRequiresPassed {
            steps: vec!["lint".to_string()],
            hard: true,
        };
        let mut overrides = HashMap::new();

        let base_rp = effective_requires_passed(&step, "test", &overrides);
        assert_eq!(base_rp.steps, vec!["lint"]);
        assert!(base_rp.hard);

        assert_eq!(
            effective_recorded_result_reuse(&step, "test", &overrides, None, false, false),
            RecordedResultReuse::DisabledByConfig
        );
        assert_eq!(
            effective_recorded_result_reuse(&step, "test", &overrides, None, true, false),
            RecordedResultReuse::Allowed
        );
        assert_eq!(
            effective_recorded_result_reuse(&step, "test", &overrides, Some(false), true, false),
            RecordedResultReuse::DisabledByConfig
        );

        step.behavior.reuse_recorded_result = Some(true);
        assert_eq!(
            effective_recorded_result_reuse(&step, "test", &overrides, Some(false), true, false),
            RecordedResultReuse::Allowed
        );

        overrides.insert(
            "test".to_string(),
            StepOverride {
                requires_passed: Some(RequiresPassedConfig::Detailed(RequiresPassedSpec {
                    steps: vec!["review".to_string()],
                    hard: false,
                })),
                reuse_recorded_result: Some(false),
                ..Default::default()
            },
        );
        let ov_rp = effective_requires_passed(&step, "test", &overrides);
        assert_eq!(ov_rp.steps, vec!["review"]);
        assert!(!ov_rp.hard);
        assert_eq!(
            effective_recorded_result_reuse(&step, "test", &overrides, Some(true), true, false),
            RecordedResultReuse::DisabledByConfig
        );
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

        assert_eq!(
            effective_recorded_result_reuse(&step, "test", &overrides, Some(true), true, true),
            RecordedResultReuse::DisabledByFresh
        );
        assert_eq!(
            effective_recorded_result_reuse(&step, "test", &HashMap::new(), None, true, true),
            RecordedResultReuse::DisabledByFresh
        );
        assert_eq!(
            effective_recorded_result_reuse(&step, "test", &overrides, Some(true), true, false),
            RecordedResultReuse::Allowed
        );
    }

    #[test]
    fn recorded_result_reuse_disabled_reason_explains_why_step_runs() {
        assert_eq!(RecordedResultReuse::Allowed.disabled_reason(), None);
        assert_eq!(
            RecordedResultReuse::DisabledByConfig.disabled_reason(),
            Some("recorded result reuse disabled; running step")
        );
        assert_eq!(
            RecordedResultReuse::DisabledByFresh.disabled_reason(),
            Some("--fresh given; ignoring recorded results and running step")
        );
    }
}
