//! Shared runner helper for evaluating and recording tree-keyed step results.

use std::collections::HashMap;
use std::path::Path;

use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::config::StateSettings;
use crate::state::git_tree::{
    any_path_matches_inputs, capture_worktree_tree, diff_tree_paths, inspect_worktree,
    is_clean_on_baseline_branch, WorktreeGitContext,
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
}

/// Per-run coordinator for tree-keyed step result lookup and persistence.
pub struct TreeRunSession<'a> {
    state_settings: &'a StateSettings,
    worktree: WorktreeGitContext,
    project_root: &'a Path,
    workflow_name: &'a str,
    active_environment: Option<&'a str>,
}

impl<'a> TreeRunSession<'a> {
    /// Create a session when `state_settings` uses tree mode and `project_root`
    /// is inside a git repository. Returns `None` otherwise.
    pub fn try_new(
        state_settings: &'a StateSettings,
        project_root: &'a Path,
        workflow_name: &'a str,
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
        let input_files = step_overrides
            .get(&step.name)
            .and_then(|ov| ov.input_files.clone())
            .unwrap_or_else(|| step.execution.input_files.clone());

        let starting_tree = capture_worktree_tree(self.project_root)?;
        let started_clean_on_baseline_branch = is_clean_on_baseline_branch(
            self.project_root,
            &self.state_settings.baseline_branch,
            &starting_tree,
        );
        let key = compute_step_result_key(&KeyComputeInputs {
            step,
            input_files: &input_files,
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
        })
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

        let eval = store.evaluate_step(
            &prepared.key,
            &prepared.starting_tree,
            &prepared.input_files,
            self.project_root,
            self.worktree.project_subpath.as_deref(),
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

                if tree_after != starting_tree {
                    let changed_during_run =
                        diff_tree_paths(self.project_root, starting_tree, &tree_after);
                    let inputs_modified = match changed_during_run {
                        None => true,
                        Some(ref paths) => {
                            prepared.input_files.is_empty()
                                || any_path_matches_inputs(
                                    paths,
                                    &prepared.input_files,
                                    self.worktree.project_subpath.as_deref(),
                                )
                        }
                    };
                    if inputs_modified {
                        tracing::warn!(
                            "Inputs for step '{}' changed during execution; result was not recorded",
                            prepared.key.step
                        );
                        return;
                    }
                }

                let update_baseline = if started_clean_on_baseline_branch {
                    Some(self.state_settings.baseline_branch.clone())
                } else {
                    None
                };

                store.record_pass(
                    &prepared.key,
                    starting_tree.to_string(),
                    result.duration,
                    result.exit_code,
                    update_baseline,
                );
                self.save_store(store);
            }
            StepStatus::Failed => {
                store.record_failure(
                    &prepared.key,
                    starting_tree.to_string(),
                    result.duration,
                    result.exit_code,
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
pub fn evaluate_step_tree_outcome(
    session: Option<&TreeRunSession<'_>>,
    store: &mut Option<TreeResultStore>,
    prepared: Option<&PreparedTreeStep>,
    dry_run: bool,
) -> Option<TreeSatisfactionOutcome> {
    let (Some(session), Some(store)) = (session, store.as_mut()) else {
        return None;
    };
    Some(session.evaluate_prepared(store, prepared, dry_run))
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
        let session = TreeRunSession::try_new(&settings, &repo, "default", None).unwrap();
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
        let session = TreeRunSession::try_new(&settings, &repo, "default", None).unwrap();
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
        let session = TreeRunSession::try_new(&settings, &repo, "default", None).unwrap();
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
}
