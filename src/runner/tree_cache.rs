//! Shared runner helper for evaluating and recording tree-keyed step results.

use std::collections::HashMap;
use std::path::Path;

use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::config::state::ResolvedRequiresPassed;
use crate::config::{StateSettings, StepResultKeyConfig};
use crate::runner::decision::RecordedResultReuse;
use crate::state::declared_inputs::DeclaredKeyInputs;
use crate::state::git_tree::{
    any_path_matches_inputs, capture_worktree_tree, compute_inputs_hash, diff_tree_paths,
    inspect_worktree, is_clean_on_baseline_branch, WorktreeGitContext,
};
use crate::state::tree_results::{
    compute_step_result_key, KeyComputeInputs, StepResultKey, TreeEvaluation, TreeResultStore,
};
use crate::steps::{ResolvedStep, StepResult, StepStatus};

/// Satisfaction verdict produced by evaluating a step against [`TreeResultStore`].
#[derive(Debug, Clone)]
pub struct TreeSatisfactionOutcome {
    /// Whether the step counts as passed without running.
    pub satisfied: bool,
    /// Human-readable explanation for the verdict.
    pub description: String,
    /// Worktree git tree OID evaluated (empty if tree capture failed).
    pub tree: String,
    /// Shared baseline tree OID used for diff comparison, if any.
    pub baseline_tree: Option<String>,
    /// True when satisfaction came from an unchanged-inputs diff against the baseline.
    pub reused_via_diff: bool,
}

impl TreeSatisfactionOutcome {
    /// Construct an unsatisfied outcome when recorded-result reuse is turned off.
    pub fn not_reused(tree: String, description: &str) -> Self {
        Self {
            satisfied: false,
            description: description.to_string(),
            tree,
            baseline_tree: None,
            reused_via_diff: false,
        }
    }
}

/// Verdict produced by evaluating a step's `requires_passed` rule against recorded tree results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredStepsGateOutcome {
    /// Whether the gate is hard (not bypassable with `--force`, `--force-all`,
    /// `force: true`, or skip prompts).
    pub hard: bool,
    /// Required step names that have not passed on their current inputs, in declaration order.
    pub missing_steps: Vec<String>,
    /// Optional detail explaining why passes could not be verified.
    pub detail: Option<String>,
}

impl RequiredStepsGateOutcome {
    /// Return whether every required step has a valid recorded pass on its current inputs.
    pub fn is_satisfied(&self) -> bool {
        self.missing_steps.is_empty()
    }
}

/// Context needed to evaluate a step's `requires_passed` prerequisites.
pub struct RequiredStepsEvalContext<'a> {
    /// Global state settings (`settings.state`).
    pub state_settings: &'a StateSettings,
    /// Active tree session when `settings.state.mode` is `tree` inside a git repo.
    pub tree_session: Option<&'a TreeRunSession<'a>>,
    /// All resolved steps in the configuration.
    pub all_steps: &'a HashMap<String, ResolvedStep>,
    /// Effective per-step workflow overrides.
    pub step_overrides: &'a HashMap<String, StepOverride>,
    /// Interpolation context for key computation.
    pub interpolation: &'a InterpolationContext,
    /// Per-step YAML base environments (for included workflows).
    pub step_base_envs: &'a HashMap<String, HashMap<String, String>>,
    /// Default workflow YAML base environment.
    pub base_env: &'a HashMap<String, String>,
    /// Parent process environment.
    pub process_env: &'a HashMap<String, String>,
}

/// Pre-execution snapshot of a step's result key, starting tree OID, and input globs.
#[derive(Debug, Clone)]
pub struct PreparedTreeStep {
    /// Result key scope for this step.
    pub key: StepResultKey,
    /// Worktree git tree OID captured before execution.
    pub starting_tree: String,
    /// Whether the worktree was cleanly checked out on the configured baseline branch before execution.
    pub started_clean_on_baseline_branch: bool,
    /// Effective input globs for this step.
    pub input_files: Vec<String>,
    /// Inputs the step declares under `result_key`, if any.
    pub declared_inputs: Option<DeclaredKeyInputs>,
}

fn effective_input_files(
    step: &ResolvedStep,
    step_overrides: &HashMap<String, StepOverride>,
) -> Vec<String> {
    step_overrides
        .get(&step.name)
        .and_then(|ov| ov.input_files.clone())
        .unwrap_or_else(|| step.execution.input_files.clone())
}

fn effective_result_key<'s>(
    step: &'s ResolvedStep,
    step_overrides: &'s HashMap<String, StepOverride>,
) -> Option<&'s StepResultKeyConfig> {
    step_overrides
        .get(&step.name)
        .and_then(|ov| ov.result_key.as_ref())
        .or(step.execution.result_key.as_ref())
}

fn files_affect_result(declared_inputs: Option<&DeclaredKeyInputs>) -> bool {
    declared_inputs.is_none_or(DeclaredKeyInputs::includes_files)
}

/// Per-run coordinator for tree-keyed step result lookup and persistence.
pub struct TreeRunSession<'a> {
    state_settings: &'a StateSettings,
    worktree: WorktreeGitContext,
    project_root: &'a Path,
    workflow_name: Option<&'a str>,
    active_environment: Option<&'a str>,
}

impl<'a> TreeRunSession<'a> {
    /// Create a session when `state_settings` uses tree mode and `project_root`
    /// is inside a git repository. Returns `None` otherwise.
    pub fn try_new(
        state_settings: &'a StateSettings,
        project_root: &'a Path,
        workflow_name: Option<&'a str>,
        active_environment: Option<&'a str>,
    ) -> Option<Self> {
        if !state_settings.is_tree_mode() {
            return None;
        }
        let worktree = inspect_worktree(project_root)?;
        Some(Self {
            state_settings,
            worktree,
            project_root,
            workflow_name,
            active_environment,
        })
    }

    /// Return the configured baseline branch name for this tree session.
    pub fn baseline_branch(&self) -> &str {
        &self.state_settings.baseline_branch
    }

    /// Resolve effective input globs and capture the pre-run tree OID and key.
    pub fn prepare_step(
        &self,
        step: &ResolvedStep,
        step_overrides: &HashMap<String, StepOverride>,
        interpolation: &InterpolationContext,
        step_base_env: &HashMap<String, String>,
        process_env: &HashMap<String, String>,
    ) -> Option<PreparedTreeStep> {
        let input_files = effective_input_files(step, step_overrides);
        let declared_inputs = effective_result_key(step, step_overrides).map(|result_key| {
            DeclaredKeyInputs::new(result_key, step, interpolation, step_base_env, process_env)
        });

        let starting_tree = capture_worktree_tree(self.project_root)?;
        let started_clean_on_baseline_branch = is_clean_on_baseline_branch(
            self.project_root,
            &self.state_settings.baseline_branch,
            &starting_tree,
        );
        let key = compute_step_result_key(&KeyComputeInputs {
            step,
            input_files: &input_files,
            declared_inputs: declared_inputs.as_ref(),
            state_settings: self.state_settings,
            project_root: self.project_root,
            interpolation,
            step_base_env,
            process_env,
            workflow_name: self.workflow_name,
            active_environment: self.active_environment,
            platform_override: None,
        })?;

        Some(PreparedTreeStep {
            key,
            starting_tree,
            started_clean_on_baseline_branch,
            input_files,
            declared_inputs,
        })
    }

    fn evaluate_key(
        &self,
        store: &TreeResultStore,
        key: &StepResultKey,
        current_tree: &str,
        input_files: &[String],
        declared_inputs: Option<&DeclaredKeyInputs>,
    ) -> TreeEvaluation {
        if !files_affect_result(declared_inputs) {
            return store.evaluate_declared_inputs(key, current_tree);
        }
        store.evaluate_step(
            key,
            current_tree,
            input_files,
            self.project_root,
            self.worktree.project_subpath.as_deref(),
        )
    }

    fn inputs_changed_during_run(
        &self,
        prepared: &PreparedTreeStep,
        starting_tree: &str,
        tree_after: &str,
    ) -> bool {
        let declared_inputs = prepared.declared_inputs.as_ref();
        let declared_changed = declared_inputs.is_some_and(|declared| {
            declared.fingerprint(self.project_root) != prepared.key.declared_inputs_hash
        });
        if declared_changed {
            return true;
        }
        if tree_after == starting_tree || !files_affect_result(declared_inputs) {
            return false;
        }
        match diff_tree_paths(self.project_root, starting_tree, tree_after) {
            None => true,
            Some(paths) => {
                prepared.input_files.is_empty()
                    || any_path_matches_inputs(
                        &paths,
                        &prepared.input_files,
                        self.worktree.project_subpath.as_deref(),
                    )
            }
        }
    }

    /// Evaluate whether `prepared` counts as passed in `store`.
    pub fn evaluate_prepared(
        &self,
        store: &mut TreeResultStore,
        prepared: Option<&PreparedTreeStep>,
        dry_run: bool,
    ) -> TreeSatisfactionOutcome {
        let Some(prepared) = prepared else {
            return TreeSatisfactionOutcome {
                satisfied: false,
                description: "could not compute step result key or git tree; running step"
                    .to_string(),
                tree: String::new(),
                baseline_tree: None,
                reused_via_diff: false,
            };
        };

        let eval = self.evaluate_key(
            store,
            &prepared.key,
            &prepared.starting_tree,
            &prepared.input_files,
            prepared.declared_inputs.as_ref(),
        );
        let description = eval.description();

        match eval {
            TreeEvaluation::PassedExactTree { tree, .. } => {
                if !dry_run
                    && is_clean_on_baseline_branch(
                        self.project_root,
                        &self.state_settings.baseline_branch,
                        &tree,
                    )
                {
                    store.promote_baseline(
                        &prepared.key,
                        tree.clone(),
                        self.state_settings.baseline_branch.clone(),
                    );
                    self.save_store(store);
                }
                TreeSatisfactionOutcome {
                    satisfied: true,
                    description,
                    tree,
                    baseline_tree: None,
                    reused_via_diff: false,
                }
            }
            TreeEvaluation::PassedUnchangedInputs { baseline_tree, .. } => {
                if !dry_run
                    && is_clean_on_baseline_branch(
                        self.project_root,
                        &self.state_settings.baseline_branch,
                        &prepared.starting_tree,
                    )
                {
                    store.promote_baseline(
                        &prepared.key,
                        prepared.starting_tree.clone(),
                        self.state_settings.baseline_branch.clone(),
                    );
                    self.save_store(store);
                }
                TreeSatisfactionOutcome {
                    satisfied: true,
                    description,
                    tree: prepared.starting_tree.clone(),
                    baseline_tree: Some(baseline_tree),
                    reused_via_diff: true,
                }
            }
            TreeEvaluation::PassedMatchingInputs { matched_tree, .. } => {
                if !dry_run
                    && is_clean_on_baseline_branch(
                        self.project_root,
                        &self.state_settings.baseline_branch,
                        &prepared.starting_tree,
                    )
                {
                    store.promote_baseline(
                        &prepared.key,
                        prepared.starting_tree.clone(),
                        self.state_settings.baseline_branch.clone(),
                    );
                    self.save_store(store);
                }
                TreeSatisfactionOutcome {
                    satisfied: true,
                    description,
                    tree: prepared.starting_tree.clone(),
                    baseline_tree: Some(matched_tree),
                    reused_via_diff: true,
                }
            }
            TreeEvaluation::FailedExactTree { tree, .. } => TreeSatisfactionOutcome {
                satisfied: false,
                description,
                tree,
                baseline_tree: None,
                reused_via_diff: false,
            },
            TreeEvaluation::InputsChanged { baseline_tree, .. }
            | TreeEvaluation::BaselineDiffUnavailable { baseline_tree } => {
                TreeSatisfactionOutcome {
                    satisfied: false,
                    description,
                    tree: prepared.starting_tree.clone(),
                    baseline_tree: Some(baseline_tree),
                    reused_via_diff: false,
                }
            }
            TreeEvaluation::NoBaseline => TreeSatisfactionOutcome {
                satisfied: false,
                description,
                tree: prepared.starting_tree.clone(),
                baseline_tree: None,
                reused_via_diff: false,
            },
        }
    }

    /// Record the outcome of an executed step in `store`.
    pub fn record_outcome(
        &self,
        store: &mut TreeResultStore,
        prepared: Option<&PreparedTreeStep>,
        result: &StepResult,
        dry_run: bool,
    ) {
        if dry_run || !result.actually_executed() {
            return;
        }
        let Some(prepared) = prepared else {
            return;
        };

        let (starting_tree, started_clean_on_baseline_branch) = match result.starting_tree.as_ref()
        {
            Some(captured) => (captured.tree.as_str(), captured.clean_on_baseline_branch),
            None => (
                prepared.starting_tree.as_str(),
                prepared.started_clean_on_baseline_branch,
            ),
        };

        match result.status() {
            StepStatus::Completed => {
                let Some(tree_after) = capture_worktree_tree(self.project_root) else {
                    tracing::warn!(
                        "Could not capture git tree after step '{}'; result was not recorded",
                        prepared.key.step
                    );
                    return;
                };

                if self.inputs_changed_during_run(prepared, starting_tree, &tree_after) {
                    tracing::warn!(
                        "Inputs for step '{}' changed during execution; result was not recorded",
                        prepared.key.step
                    );
                    return;
                }

                let inputs_hash = if tree_after == starting_tree {
                    compute_inputs_hash(
                        self.project_root,
                        starting_tree,
                        &prepared.input_files,
                        self.worktree.project_subpath.as_deref(),
                    )
                } else {
                    None
                };

                let update_baseline = if started_clean_on_baseline_branch {
                    Some(self.state_settings.baseline_branch.clone())
                } else {
                    None
                };

                store.record_pass_with_inputs(
                    &prepared.key,
                    starting_tree.to_string(),
                    result.duration,
                    result.exit_code,
                    update_baseline,
                    inputs_hash,
                );
                self.save_store(store);
            }
            StepStatus::Failed => {
                let inputs_hash = compute_inputs_hash(
                    self.project_root,
                    starting_tree,
                    &prepared.input_files,
                    self.worktree.project_subpath.as_deref(),
                );
                store.record_failure_with_inputs(
                    &prepared.key,
                    starting_tree.to_string(),
                    result.duration,
                    result.exit_code,
                    inputs_hash,
                );
                self.save_store(store);
            }
            StepStatus::Skipped if !result.success => {
                let inputs_hash = compute_inputs_hash(
                    self.project_root,
                    starting_tree,
                    &prepared.input_files,
                    self.worktree.project_subpath.as_deref(),
                );
                store.record_failure_with_inputs(
                    &prepared.key,
                    starting_tree.to_string(),
                    result.duration,
                    result.exit_code,
                    inputs_hash,
                );
                self.save_store(store);
            }
            _ => {}
        }
    }

    fn save_store(&self, store: &mut TreeResultStore) {
        if let Err(err) = store.save(self.state_settings.effective_max_entries()) {
            tracing::warn!("Failed to persist tree result store: {err}");
        }
    }
}

/// Evaluate a prepared step against the shared tree result store when both are active.
///
/// When `reuse` is not [`RecordedResultReuse::Allowed`], returns an unsatisfied
/// outcome so the step executes rather than reusing a recorded pass or falling
/// back to the time-based rerun window.
pub fn evaluate_step_tree_outcome(
    session: Option<&TreeRunSession<'_>>,
    store: &mut Option<TreeResultStore>,
    prepared: Option<&PreparedTreeStep>,
    dry_run: bool,
    reuse: RecordedResultReuse,
) -> Option<TreeSatisfactionOutcome> {
    let (Some(session), Some(store)) = (session, store.as_mut()) else {
        return None;
    };
    if let Some(reason) = reuse.disabled_reason() {
        let tree = prepared
            .map(|p| p.starting_tree.clone())
            .unwrap_or_default();
        return Some(TreeSatisfactionOutcome::not_reused(tree, reason));
    }
    store.refresh_from_disk();
    Some(session.evaluate_prepared(store, prepared, dry_run))
}

/// Evaluate a step's `requires_passed` rule against the shared tree result store.
///
/// Returns `None` when `requires_passed` lists no required steps.
pub fn evaluate_required_steps_gate(
    requires_passed: &ResolvedRequiresPassed,
    eval_ctx: &RequiredStepsEvalContext<'_>,
    store: &mut Option<TreeResultStore>,
) -> Option<RequiredStepsGateOutcome> {
    if requires_passed.is_empty() {
        return None;
    }

    let (Some(session), Some(store)) = (eval_ctx.tree_session, store.as_mut()) else {
        let detail = if !eval_ctx.state_settings.is_tree_mode() {
            "tree-keyed state is not enabled; set settings.state.mode: tree".to_string()
        } else {
            "git repository is required to verify tree-keyed step results".to_string()
        };
        return Some(RequiredStepsGateOutcome {
            hard: requires_passed.hard,
            missing_steps: requires_passed.steps.clone(),
            detail: Some(detail),
        });
    };

    store.refresh_from_disk();

    let Some(current_tree) = capture_worktree_tree(session.project_root) else {
        return Some(RequiredStepsGateOutcome {
            hard: requires_passed.hard,
            missing_steps: requires_passed.steps.clone(),
            detail: Some("could not capture current git tree".to_string()),
        });
    };

    let mut missing_steps = Vec::new();
    for req_name in &requires_passed.steps {
        let Some(req_step) = eval_ctx.all_steps.get(req_name) else {
            missing_steps.push(req_name.clone());
            continue;
        };
        let req_input_files = effective_input_files(req_step, eval_ctx.step_overrides);
        let req_base_env = eval_ctx
            .step_base_envs
            .get(req_name)
            .unwrap_or(eval_ctx.base_env);
        let req_declared_inputs =
            effective_result_key(req_step, eval_ctx.step_overrides).map(|result_key| {
                DeclaredKeyInputs::new(
                    result_key,
                    req_step,
                    eval_ctx.interpolation,
                    req_base_env,
                    eval_ctx.process_env,
                )
            });
        let Some(req_key) = compute_step_result_key(&KeyComputeInputs {
            step: req_step,
            input_files: &req_input_files,
            declared_inputs: req_declared_inputs.as_ref(),
            state_settings: session.state_settings,
            project_root: session.project_root,
            interpolation: eval_ctx.interpolation,
            step_base_env: req_base_env,
            process_env: eval_ctx.process_env,
            workflow_name: session.workflow_name,
            active_environment: session.active_environment,
            platform_override: None,
        }) else {
            missing_steps.push(req_name.clone());
            continue;
        };

        let eval = session.evaluate_key(
            store,
            &req_key,
            &current_tree,
            &req_input_files,
            req_declared_inputs.as_ref(),
        );
        if !eval.is_passed() {
            missing_steps.push(req_name.clone());
        }
    }

    Some(RequiredStepsGateOutcome {
        hard: requires_passed.hard,
        missing_steps,
        detail: None,
    })
}

/// Record a step's execution outcome in the shared tree result store when both are active.
pub fn record_step_tree_outcome(
    session: Option<&TreeRunSession<'_>>,
    store: &mut Option<TreeResultStore>,
    prepared: Option<&PreparedTreeStep>,
    result: &StepResult,
    dry_run: bool,
) {
    if let (Some(session), Some(store)) = (session, store.as_mut()) {
        session.record_outcome(store, prepared, result, dry_run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BivvyConfig, StateMode, StepConfig, WorkflowConfig, WorkflowStepEntry};
    use crate::runner::{RunContext, RunOptions, WorkflowRunner};
    use crate::state::git_tree::test_support::{init_sample_repo, run_git};
    use crate::steps::ResolvedStep;
    use std::fs;
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn mid_run_input_edit_prevents_recording_while_non_input_edit_still_records() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_sample_repo(&repo);

        let settings = StateSettings {
            mode: StateMode::Tree,
            ..Default::default()
        };
        let session = TreeRunSession::try_new(&settings, &repo, Some("default"), None).unwrap();
        let mut store = TreeResultStore::load(temp.path().join("results.json"));

        let mut step_cfg = StepConfig::default();
        step_cfg.execution.command = Some("true".to_string());
        step_cfg.execution.input_files = vec!["src/**".to_string()];
        let step = ResolvedStep::from_config("test", &step_cfg, None);

        let overrides = HashMap::new();
        let interp = InterpolationContext::new();
        let env = HashMap::new();

        let prepared = session
            .prepare_step(&step, &overrides, &interp, &env, &env)
            .unwrap();

        fs::write(repo.join("src/lib.rs"), "pub fn edited_mid_run() {}\n").unwrap();
        let ok_res = StepResult::success("test", Duration::from_millis(10), Some(0), None);
        session.record_outcome(&mut store, Some(&prepared), &ok_res, false);
        assert!(store.baseline(&prepared.key).is_none());
        assert!(store
            .tree_entry(&prepared.key, &prepared.starting_tree)
            .is_none());

        let prepared_2 = session
            .prepare_step(&step, &overrides, &interp, &env, &env)
            .unwrap();
        fs::write(repo.join("docs/readme.md"), "non-input edit\n").unwrap();
        session.record_outcome(&mut store, Some(&prepared_2), &ok_res, false);
        let after_tree = capture_worktree_tree(&repo).unwrap();
        assert_ne!(after_tree, prepared_2.starting_tree);
        assert!(store
            .tree_entry(&prepared_2.key, &prepared_2.starting_tree)
            .is_some());
        assert!(store.tree_entry(&prepared_2.key, &after_tree).is_none());
    }

    #[test]
    fn declared_command_output_changing_mid_run_prevents_recording() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_sample_repo(&repo);

        let settings = StateSettings {
            mode: StateMode::Tree,
            ..Default::default()
        };
        let session = TreeRunSession::try_new(&settings, &repo, Some("default"), None).unwrap();
        let mut store = TreeResultStore::load(temp.path().join("results.json"));
        let step_cfg: StepConfig = serde_yaml::from_str(
            "command: git status\nresult_key:\n  commands: [git diff --cached]\n  files: false\n",
        )
        .unwrap();
        let step = ResolvedStep::from_config("review", &step_cfg, None);
        let env = HashMap::new();
        let prepare = || {
            session
                .prepare_step(
                    &step,
                    &HashMap::new(),
                    &InterpolationContext::new(),
                    &env,
                    &env,
                )
                .unwrap()
        };
        let passed = StepResult::success("review", Duration::from_millis(10), Some(0), None);

        let staged_mid_run = prepare();
        fs::write(repo.join("src/lib.rs"), "pub fn staged() {}\n").unwrap();
        run_git(&repo, &["add", "src/lib.rs"]);
        session.record_outcome(&mut store, Some(&staged_mid_run), &passed, false);
        assert!(
            !session
                .evaluate_prepared(&mut store, Some(&staged_mid_run), false)
                .satisfied
        );

        let edited_mid_run = prepare();
        fs::write(repo.join("src/lib.rs"), "pub fn unstaged() {}\n").unwrap();
        session.record_outcome(&mut store, Some(&edited_mid_run), &passed, false);
        assert!(
            session
                .evaluate_prepared(&mut store, Some(&prepare()), false)
                .satisfied
        );
    }

    #[test]
    fn env_file_changing_mid_run_prevents_recording_under_either_value() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let env_file = temp.path().join("review.env");
        fs::create_dir_all(&repo).unwrap();
        init_sample_repo(&repo);

        let settings = StateSettings {
            mode: StateMode::Tree,
            ..Default::default()
        };
        let session = TreeRunSession::try_new(&settings, &repo, Some("default"), None).unwrap();
        let mut store = TreeResultStore::load(temp.path().join("results.json"));
        let step_cfg: StepConfig = serde_yaml::from_str(&format!(
            "command: git status\nenv_file: '{}'\nresult_key:\n  env: [REVIEW_LEVEL]\n",
            env_file.display()
        ))
        .unwrap();
        let step = ResolvedStep::from_config("review", &step_cfg, None);
        let env = HashMap::new();
        let prepare = || {
            session
                .prepare_step(
                    &step,
                    &HashMap::new(),
                    &InterpolationContext::new(),
                    &env,
                    &env,
                )
                .unwrap()
        };
        let passed = StepResult::success("review", Duration::from_millis(10), Some(0), None);

        fs::write(&env_file, "REVIEW_LEVEL=basic\n").unwrap();
        let prepared = prepare();
        fs::write(&env_file, "REVIEW_LEVEL=strict\n").unwrap();
        session.record_outcome(&mut store, Some(&prepared), &passed, false);

        for level in ["basic", "strict"] {
            fs::write(&env_file, format!("REVIEW_LEVEL={level}\n")).unwrap();
            let outcome = session.evaluate_prepared(&mut store, Some(&prepare()), false);
            assert!(!outcome.satisfied, "level={level}");
        }

        let unchanged = prepare();
        session.record_outcome(&mut store, Some(&unchanged), &passed, false);
        assert!(
            session
                .evaluate_prepared(&mut store, Some(&prepare()), false)
                .satisfied
        );
    }

    #[test]
    fn run_with_progress_sequential_and_parallel_reuse_tree_results() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let wt = temp.path().join("wt");
        let count_file = temp.path().join("runs.txt");
        fs::create_dir_all(&repo).unwrap();
        init_sample_repo(&repo);
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat",
                wt.to_str().unwrap(),
                "main",
            ],
        );

        let results_path = temp.path().join("results.json");

        for parallel in [false, true] {
            let _ = fs::remove_file(&count_file);
            let _ = fs::remove_file(&results_path);

            let mut config = BivvyConfig::default();
            config.settings.execution.parallel = parallel;
            config.settings.state.mode = StateMode::Tree;

            let mut step_cfg = StepConfig::default();
            step_cfg.execution.command = Some(format!("printf x >> '{}'", count_file.display()));
            step_cfg.execution.input_files = vec!["src/**".to_string()];
            config.steps.insert("rust".to_string(), step_cfg.clone());
            config.workflows.insert(
                "default".to_string(),
                WorkflowConfig {
                    steps: vec![WorkflowStepEntry::step("rust")],
                    ..Default::default()
                },
            );

            let mut steps = HashMap::new();
            steps.insert(
                "rust".to_string(),
                ResolvedStep::from_config("rust", &step_cfg, None),
            );

            let options = RunOptions::default();
            let interp = InterpolationContext::new();
            let env = HashMap::new();

            let mut runner_main = WorkflowRunner::new(&config, steps.clone())
                .with_tree_result_store(TreeResultStore::load(results_path.clone()));
            let ctx_main = RunContext {
                options: &options,
                interpolation: &interp,
                project_root: &repo,
                base_env: &env,
                process_env: &env,
            };
            let res_main = runner_main.run(&ctx_main).unwrap();
            assert!(res_main.success);
            assert_eq!(fs::read_to_string(&count_file).unwrap(), "x");

            fs::write(wt.join("docs/readme.md"), format!("parallel={parallel}\n")).unwrap();
            let mut runner_wt = WorkflowRunner::new(&config, steps)
                .with_tree_result_store(TreeResultStore::load(results_path.clone()));
            let ctx_wt = RunContext {
                options: &options,
                interpolation: &interp,
                project_root: &wt,
                base_env: &env,
                process_env: &env,
            };
            let res_wt = runner_wt.run(&ctx_wt).unwrap();
            assert!(res_wt.success);
            assert!(res_wt.steps[0].skipped);
            assert_eq!(fs::read_to_string(&count_file).unwrap(), "x");
        }
    }

    fn tree_mode_step(command: String) -> StepConfig {
        let mut step_cfg = StepConfig::default();
        step_cfg.execution.command = Some(command);
        step_cfg.execution.input_files = vec!["src/**".to_string()];
        step_cfg
    }

    fn run_tree_workflow(
        config: &BivvyConfig,
        steps: &HashMap<String, ResolvedStep>,
        results_path: &Path,
        repo: &Path,
        fresh: bool,
    ) -> crate::runner::WorkflowResult {
        let options = RunOptions {
            fresh,
            ..Default::default()
        };
        let interp = InterpolationContext::new();
        let env = HashMap::new();
        let mut runner = WorkflowRunner::new(config, steps.clone())
            .with_tree_result_store(TreeResultStore::load(results_path.to_path_buf()));
        runner
            .run(&RunContext {
                options: &options,
                interpolation: &interp,
                project_root: repo,
                base_env: &env,
                process_env: &env,
            })
            .unwrap()
    }

    #[test]
    fn evaluate_step_tree_outcome_ignores_recorded_pass_unless_reuse_is_allowed() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_sample_repo(&repo);

        let settings = StateSettings {
            mode: StateMode::Tree,
            ..Default::default()
        };
        let session = TreeRunSession::try_new(&settings, &repo, Some("default"), None).unwrap();
        let mut store = Some(TreeResultStore::load(temp.path().join("results.json")));
        let step = ResolvedStep::from_config("test", &tree_mode_step("true".to_string()), None);
        let overrides = HashMap::new();
        let interp = InterpolationContext::new();
        let env = HashMap::new();
        let prepared = session
            .prepare_step(&step, &overrides, &interp, &env, &env)
            .unwrap();
        let ok_res = StepResult::success("test", Duration::from_millis(10), Some(0), None);
        record_step_tree_outcome(Some(&session), &mut store, Some(&prepared), &ok_res, false);

        let reused = evaluate_step_tree_outcome(
            Some(&session),
            &mut store,
            Some(&prepared),
            false,
            RecordedResultReuse::Allowed,
        )
        .unwrap();
        assert!(reused.satisfied);

        let fresh = evaluate_step_tree_outcome(
            Some(&session),
            &mut store,
            Some(&prepared),
            false,
            RecordedResultReuse::DisabledByFresh,
        )
        .unwrap();
        assert!(!fresh.satisfied);
        assert_eq!(
            fresh.description,
            "--fresh given; ignoring recorded results and running step"
        );
        assert_eq!(fresh.tree, prepared.starting_tree);
        assert_eq!(fresh.baseline_tree, None);
        assert!(!fresh.reused_via_diff);

        let disabled = evaluate_step_tree_outcome(
            Some(&session),
            &mut store,
            Some(&prepared),
            false,
            RecordedResultReuse::DisabledByConfig,
        )
        .unwrap();
        assert!(!disabled.satisfied);
        assert_eq!(
            disabled.description,
            "recorded result reuse disabled; running step"
        );
    }

    #[test]
    fn evaluate_step_tree_outcome_without_tree_session_returns_none_even_with_fresh() {
        let temp = TempDir::new().unwrap();
        let mut store = Some(TreeResultStore::load(temp.path().join("results.json")));

        let outcome = evaluate_step_tree_outcome(
            None,
            &mut store,
            None,
            false,
            RecordedResultReuse::DisabledByFresh,
        );

        assert!(outcome.is_none());
    }

    #[test]
    fn run_with_fresh_reruns_reused_tree_result_and_records_it_again() {
        for parallel in [false, true] {
            let temp = TempDir::new().unwrap();
            let repo = temp.path().join("repo");
            let count_file = temp.path().join("runs.txt");
            let results_path = temp.path().join("results.json");
            fs::create_dir_all(&repo).unwrap();
            init_sample_repo(&repo);

            let mut config = BivvyConfig::default();
            config.settings.execution.parallel = parallel;
            config.settings.state.mode = StateMode::Tree;
            let step_cfg = tree_mode_step(format!("printf x >> '{}'", count_file.display()));
            config.steps.insert("rust".to_string(), step_cfg.clone());
            config.workflows.insert(
                "default".to_string(),
                WorkflowConfig {
                    steps: vec![WorkflowStepEntry::step("rust")],
                    ..Default::default()
                },
            );
            let mut steps = HashMap::new();
            steps.insert(
                "rust".to_string(),
                ResolvedStep::from_config("rust", &step_cfg, None),
            );

            let first = run_tree_workflow(&config, &steps, &results_path, &repo, false);
            assert!(first.success);
            assert_eq!(fs::read_to_string(&count_file).unwrap(), "x");

            let reused = run_tree_workflow(&config, &steps, &results_path, &repo, false);
            assert!(reused.steps[0].skipped, "parallel={parallel}");
            assert_eq!(fs::read_to_string(&count_file).unwrap(), "x");

            let fresh = run_tree_workflow(&config, &steps, &results_path, &repo, true);
            assert!(fresh.success);
            assert!(!fresh.steps[0].skipped, "parallel={parallel}");
            assert_eq!(fs::read_to_string(&count_file).unwrap(), "xx");

            let after_fresh = run_tree_workflow(&config, &steps, &results_path, &repo, false);
            assert!(after_fresh.steps[0].skipped, "parallel={parallel}");
            assert_eq!(fs::read_to_string(&count_file).unwrap(), "xx");
        }
    }

    #[test]
    fn mid_run_non_input_edit_on_clean_main_records_starting_tree_as_baseline_only() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_sample_repo(&repo);

        let settings = StateSettings {
            mode: StateMode::Tree,
            ..Default::default()
        };
        let session = TreeRunSession::try_new(&settings, &repo, Some("default"), None).unwrap();
        let mut store = TreeResultStore::load(temp.path().join("results.json"));

        let mut step_cfg = StepConfig::default();
        step_cfg.execution.command = Some("true".to_string());
        step_cfg.execution.input_files = vec!["src/**".to_string()];
        let step = ResolvedStep::from_config("test", &step_cfg, None);

        let overrides = HashMap::new();
        let interp = InterpolationContext::new();
        let env = HashMap::new();

        let prepared = session
            .prepare_step(&step, &overrides, &interp, &env, &env)
            .unwrap();
        assert!(prepared.started_clean_on_baseline_branch);

        fs::write(repo.join("docs/readme.md"), "edited while running\n").unwrap();
        let after_tree = capture_worktree_tree(&repo).unwrap();
        assert_ne!(after_tree, prepared.starting_tree);

        let ok_res = StepResult::success("test", Duration::from_millis(10), Some(0), None);
        session.record_outcome(&mut store, Some(&prepared), &ok_res, false);

        assert_eq!(
            store.baseline(&prepared.key).map(|b| b.tree.as_str()),
            Some(prepared.starting_tree.as_str())
        );
        assert!(store
            .tree_entry(&prepared.key, &prepared.starting_tree)
            .is_some());
        assert!(store.tree_entry(&prepared.key, &after_tree).is_none());
    }

    #[test]
    fn record_outcome_uses_attempt_starting_tree_for_pass_and_failure() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_sample_repo(&repo);

        let settings = StateSettings {
            mode: StateMode::Tree,
            ..Default::default()
        };
        let session = TreeRunSession::try_new(&settings, &repo, Some("default"), None).unwrap();
        let mut store = TreeResultStore::load(temp.path().join("results.json"));

        let mut step_cfg = StepConfig::default();
        step_cfg.execution.command = Some("true".to_string());
        step_cfg.execution.input_files = vec!["src/**".to_string()];
        let step = ResolvedStep::from_config("test", &step_cfg, None);

        let overrides = HashMap::new();
        let interp = InterpolationContext::new();
        let env = HashMap::new();

        let prepared = session
            .prepare_step(&step, &overrides, &interp, &env, &env)
            .unwrap();

        fs::write(repo.join("src/lib.rs"), "pub fn attempt_two() {}\n").unwrap();
        let attempt_tree = capture_worktree_tree(&repo).unwrap();
        assert_ne!(attempt_tree, prepared.starting_tree);

        let ok_res = StepResult::success("test", Duration::from_millis(10), Some(0), None)
            .with_starting_tree(Some(crate::steps::CapturedStartingTree {
                tree: attempt_tree.clone(),
                clean_on_baseline_branch: false,
            }));
        session.record_outcome(&mut store, Some(&prepared), &ok_res, false);

        assert!(store.tree_entry(&prepared.key, &attempt_tree).is_some());
        assert!(store
            .tree_entry(&prepared.key, &prepared.starting_tree)
            .is_none());

        fs::write(repo.join("src/lib.rs"), "pub fn broken_attempt() {}\n").unwrap();
        let failed_tree = capture_worktree_tree(&repo).unwrap();
        let fail_res =
            StepResult::failure("test", Duration::from_millis(10), "boom".to_string(), None)
                .with_starting_tree(Some(crate::steps::CapturedStartingTree {
                    tree: failed_tree.clone(),
                    clean_on_baseline_branch: false,
                }));
        session.record_outcome(&mut store, Some(&prepared), &fail_res, false);

        let failed_entry = store.tree_entry(&prepared.key, &failed_tree).unwrap();
        assert_eq!(
            failed_entry.outcome,
            crate::state::tree_results::TreeStepOutcome::Failed
        );
    }

    #[test]
    fn workflow_runner_sequential_and_parallel_enforce_requires_passed_and_reuse_setting() {
        use crate::config::RequiresPassedConfig;
        use std::collections::HashSet;

        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let lint_log = temp.path().join("lint.log");
        let test_log = temp.path().join("test.log");
        let results_path = temp.path().join("results.json");
        fs::create_dir_all(&repo).unwrap();
        init_sample_repo(&repo);

        for parallel in [false, true] {
            let _ = fs::remove_file(&lint_log);
            let _ = fs::remove_file(&test_log);
            let _ = fs::remove_file(&results_path);

            let mut config = BivvyConfig::default();
            config.settings.execution.parallel = parallel;
            config.settings.state.mode = StateMode::Tree;

            let mut lint_cfg = StepConfig::default();
            lint_cfg.execution.command = Some(format!("printf x >> '{}'", lint_log.display()));
            lint_cfg.execution.input_files = vec!["src/**".to_string()];
            lint_cfg.behavior.reuse_recorded_result = Some(false);

            let mut test_cfg = StepConfig::default();
            test_cfg.execution.command = Some(format!("printf x >> '{}'", test_log.display()));
            test_cfg.execution.input_files = vec!["src/**".to_string()];
            test_cfg.requires_passed = Some(RequiresPassedConfig::Steps(vec!["lint".to_string()]));
            test_cfg.behavior.reuse_recorded_result = Some(true);

            config.steps.insert("lint".to_string(), lint_cfg.clone());
            config.steps.insert("test".to_string(), test_cfg.clone());
            config.workflows.insert(
                "default".to_string(),
                WorkflowConfig {
                    steps: vec![
                        WorkflowStepEntry::step("test"),
                        WorkflowStepEntry::step("lint"),
                    ],
                    ..Default::default()
                },
            );

            let mut steps = HashMap::new();
            steps.insert(
                "lint".to_string(),
                ResolvedStep::from_config("lint", &lint_cfg, None),
            );
            steps.insert(
                "test".to_string(),
                ResolvedStep::from_config("test", &test_cfg, None),
            );

            let interp = InterpolationContext::new();
            let env = HashMap::new();

            let mut only_test = HashSet::new();
            only_test.insert("test".to_string());
            let blocked_opts = RunOptions {
                only: only_test.clone(),
                force_all: true,
                ..Default::default()
            };
            let mut runner_blocked = WorkflowRunner::new(&config, steps.clone())
                .with_tree_result_store(TreeResultStore::load(results_path.clone()));
            let res_blocked = runner_blocked
                .run(&RunContext {
                    options: &blocked_opts,
                    interpolation: &interp,
                    project_root: &repo,
                    base_env: &env,
                    process_env: &env,
                })
                .unwrap();
            assert!(!res_blocked.success);
            assert!(res_blocked.has_blocked_steps);
            assert!(res_blocked.steps[0]
                .error
                .as_deref()
                .unwrap()
                .contains("'lint'"));
            assert!(!test_log.exists());

            let full_opts = RunOptions::default();
            let mut runner_full = WorkflowRunner::new(&config, steps.clone())
                .with_tree_result_store(TreeResultStore::load(results_path.clone()));
            let res_full = runner_full
                .run(&RunContext {
                    options: &full_opts,
                    interpolation: &interp,
                    project_root: &repo,
                    base_env: &env,
                    process_env: &env,
                })
                .unwrap();
            assert!(res_full.success);
            assert!(!res_full.has_blocked_steps);
            assert_eq!(fs::read_to_string(&lint_log).unwrap(), "x");
            assert_eq!(fs::read_to_string(&test_log).unwrap(), "x");

            let mut runner_again = WorkflowRunner::new(&config, steps)
                .with_tree_result_store(TreeResultStore::load(results_path.clone()));
            let res_again = runner_again
                .run(&RunContext {
                    options: &full_opts,
                    interpolation: &interp,
                    project_root: &repo,
                    base_env: &env,
                    process_env: &env,
                })
                .unwrap();
            assert!(res_again.success);
            assert_eq!(fs::read_to_string(&lint_log).unwrap(), "xx");
            assert_eq!(fs::read_to_string(&test_log).unwrap(), "x");
        }
    }
}
