//! Shared repo-scoped step result store keyed by baseline tree and worktree diff.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::interpolation::{interpolate_if_needed, InterpolationContext};
use crate::config::StateSettings;
use crate::error::{BivvyError, Result};
use crate::steps::ResolvedStep;

use super::declared_inputs::{prune_declared_input_scopes, DeclaredKeyInputs};
use super::git_tree::{compute_inputs_hash, diff_tree_paths, matching_input_paths};

/// Current on-disk schema version for `results.json`.
pub const TREE_RESULTS_SCHEMA_VERSION: u32 = 1;

/// Return the canonical platform identifier (`{os}-{arch}`).
pub fn current_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Identifies a step's result scope inside a repository's shared result store.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StepResultKey {
    /// Step name.
    pub step: String,
    /// Platform identifier (e.g. `macos-aarch64`), when enabled in key config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Deterministic SHA-256 hex digest of step settings, env, and key commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_hash: Option<String>,
    /// Active Bivvy environment name, when enabled in key config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Workflow name, when enabled in key config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// Deterministic SHA-256 hex digest of the inputs the step declares under `result_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_inputs_hash: Option<String>,
}

impl StepResultKey {
    /// Compute a stable hex identifier for this key tuple.
    pub fn scope_id(&self) -> String {
        let mut hasher = Sha256::new();
        hash_field(&mut hasher, b"step", Some(self.step.as_str()));
        hash_field(&mut hasher, b"platform", self.platform.as_deref());
        hash_field(&mut hasher, b"settings", self.settings_hash.as_deref());
        hash_field(&mut hasher, b"environment", self.environment.as_deref());
        hash_field(&mut hasher, b"workflow", self.workflow.as_deref());
        if let Some(ref declared) = self.declared_inputs_hash {
            hash_field(&mut hasher, b"declared_inputs", Some(declared));
        }
        hex::encode(hasher.finalize())
    }

    pub(super) fn without_declared_inputs(&self) -> Self {
        Self {
            declared_inputs_hash: None,
            ..self.clone()
        }
    }
}

/// Outcome recorded for a step on a specific git tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeStepOutcome {
    /// Step executed and completed successfully.
    Passed,
    /// Step executed and failed. Never treated as a pass.
    Failed,
}

/// Recorded execution result for a single git tree OID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeResultEntry {
    /// Pass or fail outcome.
    pub outcome: TreeStepOutcome,
    /// UTC timestamp when the result was recorded.
    pub recorded_at: DateTime<Utc>,
    /// Execution duration in milliseconds.
    pub duration_ms: u64,
    /// Process exit code, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Deterministic SHA-256 fingerprint of the step's matching `input_files` entries
    /// in the recorded tree, when `input_files` is non-empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs_hash: Option<String>,
}

/// Last tree that passed a step on the configured baseline branch (default `main`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineRecord {
    /// Git tree OID of the passing commit on the baseline branch.
    pub tree: String,
    /// Name of the baseline branch (for example `main`).
    pub branch: String,
    /// UTC timestamp when this baseline was recorded.
    pub recorded_at: DateTime<Utc>,
    /// Execution duration in milliseconds when the baseline was recorded.
    pub duration_ms: u64,
}

/// Persisted baseline and exact-tree results for one [`StepResultKey`] scope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepScopeData {
    /// Scope key metadata.
    pub key: StepResultKey,
    /// Shared baseline on the baseline branch, if a pass has been recorded on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<BaselineRecord>,
    /// Exact git tree OIDs mapped to their recorded pass/fail outcomes.
    #[serde(default)]
    pub trees: HashMap<String, TreeResultEntry>,
}

/// Result of judging a worktree against the shared baseline and exact-tree cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeEvaluation {
    /// The exact worktree tree already has a recorded pass.
    PassedExactTree {
        tree: String,
        entry: TreeResultEntry,
    },
    /// Diff against the shared baseline did not touch any of the step's inputs.
    PassedUnchangedInputs {
        baseline_tree: String,
        baseline_branch: String,
    },
    /// A previously recorded pass had the exact same fingerprint for this step's inputs.
    PassedMatchingInputs {
        matched_tree: String,
        entry: TreeResultEntry,
    },
    /// The exact worktree tree has a recorded failure and must not be treated as a pass.
    FailedExactTree {
        tree: String,
        entry: TreeResultEntry,
    },
    /// Diff against the shared baseline touched one or more configured inputs.
    InputsChanged {
        baseline_tree: String,
        matched_paths: Vec<String>,
    },
    /// A baseline exists, but git could not diff it against the current tree.
    BaselineDiffUnavailable { baseline_tree: String },
    /// No baseline or exact-tree pass exists for this step scope yet.
    NoBaseline,
}

impl TreeEvaluation {
    /// Return whether this evaluation counts the step as passed without running.
    pub fn is_passed(&self) -> bool {
        matches!(
            self,
            Self::PassedExactTree { .. }
                | Self::PassedUnchangedInputs { .. }
                | Self::PassedMatchingInputs { .. }
        )
    }

    /// Return a concise human-readable description of this evaluation.
    pub fn description(&self) -> String {
        match self {
            Self::PassedExactTree { tree, .. } => {
                format!("reused passed result for tree {}", short_oid(tree))
            }
            Self::PassedUnchangedInputs {
                baseline_tree,
                baseline_branch,
            } => format!(
                "step inputs unchanged relative to {} baseline {}",
                baseline_branch,
                short_oid(baseline_tree)
            ),
            Self::PassedMatchingInputs { matched_tree, .. } => format!(
                "reused passed result from tree {} (inputs unchanged)",
                short_oid(matched_tree)
            ),
            Self::FailedExactTree { tree, .. } => {
                format!(
                    "previous run failed for tree {}; re-running",
                    short_oid(tree)
                )
            }
            Self::InputsChanged {
                baseline_tree,
                matched_paths,
            } => format!(
                "{} input file(s) changed relative to baseline {}",
                matched_paths.len(),
                short_oid(baseline_tree)
            ),
            Self::BaselineDiffUnavailable { baseline_tree } => format!(
                "could not diff against baseline {}; re-running",
                short_oid(baseline_tree)
            ),
            Self::NoBaseline => "no recorded pass for this tree or baseline".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiskTreeResults {
    version: u32,
    #[serde(default)]
    scopes: HashMap<String, StepScopeData>,
}

impl Default for DiskTreeResults {
    fn default() -> Self {
        Self {
            version: TREE_RESULTS_SCHEMA_VERSION,
            scopes: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
enum PendingTreeOp {
    RecordPass {
        key: StepResultKey,
        tree: String,
        entry: TreeResultEntry,
        baseline: Option<BaselineRecord>,
    },
    RecordFailure {
        key: StepResultKey,
        tree: String,
        entry: TreeResultEntry,
    },
    PromoteBaseline {
        key: StepResultKey,
        baseline: BaselineRecord,
    },
}

/// Persistent, lock-protected store of shared step baselines and exact-tree results.
#[derive(Debug, Clone)]
pub struct TreeResultStore {
    path: PathBuf,
    scopes: HashMap<String, StepScopeData>,
    dirty_ops: Vec<PendingTreeOp>,
}

impl TreeResultStore {
    /// Load a store from `path`, falling back to an empty store if missing or unreadable.
    pub fn load(path: PathBuf) -> Self {
        let scopes = if path.exists() {
            read_disk_scopes(&path)
        } else {
            HashMap::new()
        };
        Self {
            path,
            scopes,
            dirty_ops: Vec::new(),
        }
    }

    /// Create an in-memory store not backed by a file on disk.
    pub fn empty() -> Self {
        Self {
            path: PathBuf::new(),
            scopes: HashMap::new(),
            dirty_ops: Vec::new(),
        }
    }

    /// Return the path to the backing `results.json` file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reload scopes from disk when backed by a file and no unsaved mutations exist.
    pub fn refresh_from_disk(&mut self) {
        if self.dirty_ops.is_empty() && !self.path.as_os_str().is_empty() && self.path.exists() {
            self.scopes = read_disk_scopes(&self.path);
        }
    }

    /// Return the stored baseline record for `key`, if any.
    pub fn baseline(&self, key: &StepResultKey) -> Option<&BaselineRecord> {
        self.scopes
            .get(&key.scope_id())
            .and_then(|scope| scope.baseline.as_ref())
    }

    /// Return the recorded exact-tree entry for `(key, tree)`, if any.
    pub fn tree_entry(&self, key: &StepResultKey, tree: &str) -> Option<&TreeResultEntry> {
        self.scopes
            .get(&key.scope_id())
            .and_then(|scope| scope.trees.get(tree))
    }

    /// Evaluate whether `current_tree` counts as passed for `(key, input_globs)`.
    pub fn evaluate_step(
        &self,
        key: &StepResultKey,
        current_tree: &str,
        input_globs: &[String],
        project_root: &Path,
        subpath_prefix: Option<&str>,
    ) -> TreeEvaluation {
        let Some(scope) = self.scopes.get(&key.scope_id()) else {
            return TreeEvaluation::NoBaseline;
        };

        if let Some(entry) = scope.trees.get(current_tree) {
            return match entry.outcome {
                TreeStepOutcome::Passed => TreeEvaluation::PassedExactTree {
                    tree: current_tree.to_string(),
                    entry: entry.clone(),
                },
                TreeStepOutcome::Failed => TreeEvaluation::FailedExactTree {
                    tree: current_tree.to_string(),
                    entry: entry.clone(),
                },
            };
        }

        let baseline_eval = if let Some(ref baseline) = scope.baseline {
            match diff_tree_paths(project_root, &baseline.tree, current_tree) {
                Some(changed_paths) => {
                    let matched_paths =
                        matching_input_paths(&changed_paths, input_globs, subpath_prefix);
                    if matched_paths.is_empty() {
                        return TreeEvaluation::PassedUnchangedInputs {
                            baseline_tree: baseline.tree.clone(),
                            baseline_branch: baseline.branch.clone(),
                        };
                    }
                    Some(TreeEvaluation::InputsChanged {
                        baseline_tree: baseline.tree.clone(),
                        matched_paths,
                    })
                }
                None => Some(TreeEvaluation::BaselineDiffUnavailable {
                    baseline_tree: baseline.tree.clone(),
                }),
            }
        } else {
            None
        };

        if !input_globs.is_empty() {
            if let Some(current_hash) =
                compute_inputs_hash(project_root, current_tree, input_globs, subpath_prefix)
            {
                let latest_match = latest_entry(scope.trees.iter().filter(|(_, entry)| {
                    entry.inputs_hash.as_deref() == Some(current_hash.as_str())
                }));
                if let Some((matched_tree, entry)) = latest_match {
                    if entry.outcome == TreeStepOutcome::Passed {
                        return TreeEvaluation::PassedMatchingInputs {
                            matched_tree: matched_tree.clone(),
                            entry: entry.clone(),
                        };
                    }
                }
            }
        }

        baseline_eval.unwrap_or(TreeEvaluation::NoBaseline)
    }

    /// Evaluate a step whose declared inputs alone decide whether its result still counts.
    ///
    /// The declared inputs are part of `key`, so the latest result recorded under
    /// `key` applies to every tree.
    pub fn evaluate_declared_inputs(
        &self,
        key: &StepResultKey,
        current_tree: &str,
    ) -> TreeEvaluation {
        let latest = self
            .scopes
            .get(&key.scope_id())
            .and_then(|scope| latest_entry(scope.trees.iter()));
        let Some((tree, entry)) = latest else {
            return TreeEvaluation::NoBaseline;
        };
        let (tree, entry) = (tree.clone(), entry.clone());
        match entry.outcome {
            TreeStepOutcome::Failed => TreeEvaluation::FailedExactTree { tree, entry },
            TreeStepOutcome::Passed if tree == current_tree => {
                TreeEvaluation::PassedExactTree { tree, entry }
            }
            TreeStepOutcome::Passed => TreeEvaluation::PassedMatchingInputs {
                matched_tree: tree,
                entry,
            },
        }
    }

    /// Record a passing step execution for `tree`, optionally updating the shared baseline.
    pub fn record_pass(
        &mut self,
        key: &StepResultKey,
        tree: String,
        duration: Duration,
        exit_code: Option<i32>,
        update_baseline_branch: Option<String>,
    ) {
        self.record_pass_with_inputs(key, tree, duration, exit_code, update_baseline_branch, None);
    }

    /// Record a passing step execution for `tree` along with its input fingerprint.
    pub fn record_pass_with_inputs(
        &mut self,
        key: &StepResultKey,
        tree: String,
        duration: Duration,
        exit_code: Option<i32>,
        update_baseline_branch: Option<String>,
        inputs_hash: Option<String>,
    ) {
        let now = Utc::now();
        let duration_ms = duration.as_millis() as u64;
        let entry = TreeResultEntry {
            outcome: TreeStepOutcome::Passed,
            recorded_at: now,
            duration_ms,
            exit_code,
            inputs_hash,
        };
        let baseline = update_baseline_branch.map(|branch| BaselineRecord {
            tree: tree.clone(),
            branch,
            recorded_at: now,
            duration_ms,
        });
        let op = PendingTreeOp::RecordPass {
            key: key.clone(),
            tree,
            entry,
            baseline,
        };
        apply_op(&mut self.scopes, &op);
        self.dirty_ops.push(op);
    }

    /// Record a failed step execution for `tree`.
    ///
    /// A failure is recorded for `tree` so that tree is never treated as a pass,
    /// and never updates the shared baseline.
    pub fn record_failure(
        &mut self,
        key: &StepResultKey,
        tree: String,
        duration: Duration,
        exit_code: Option<i32>,
    ) {
        self.record_failure_with_inputs(key, tree, duration, exit_code, None);
    }

    /// Record a failed step execution for `tree` along with its input fingerprint.
    pub fn record_failure_with_inputs(
        &mut self,
        key: &StepResultKey,
        tree: String,
        duration: Duration,
        exit_code: Option<i32>,
        inputs_hash: Option<String>,
    ) {
        let entry = TreeResultEntry {
            outcome: TreeStepOutcome::Failed,
            recorded_at: Utc::now(),
            duration_ms: duration.as_millis() as u64,
            exit_code,
            inputs_hash,
        };
        let op = PendingTreeOp::RecordFailure {
            key: key.clone(),
            tree,
            entry,
        };
        apply_op(&mut self.scopes, &op);
        self.dirty_ops.push(op);
    }

    /// Promote a cleanly checked-out baseline-branch tree that already passed
    /// (via exact-tree or unchanged-inputs reuse) to be the shared baseline.
    pub fn promote_baseline(&mut self, key: &StepResultKey, tree: String, branch: String) {
        let already_current = self
            .baseline(key)
            .is_some_and(|b| b.tree == tree && b.branch == branch);
        if already_current {
            return;
        }
        let baseline = BaselineRecord {
            tree,
            branch,
            recorded_at: Utc::now(),
            duration_ms: 0,
        };
        let op = PendingTreeOp::PromoteBaseline {
            key: key.clone(),
            baseline,
        };
        apply_op(&mut self.scopes, &op);
        self.dirty_ops.push(op);
    }

    /// Persist pending mutations to disk under an exclusive file lock using atomic rename.
    pub fn save(&mut self, max_entries: usize) -> Result<()> {
        if self.dirty_ops.is_empty() || self.path.as_os_str().is_empty() {
            return Ok(());
        }

        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }

        let lock_path = parent.join("results.lock");
        let _lock = crate::sys::FileLock::lock_exclusive(&lock_path)?;

        let mut disk_scopes = if self.path.exists() {
            read_disk_scopes(&self.path)
        } else {
            HashMap::new()
        };

        let mut touched_scopes = Vec::new();
        for op in &self.dirty_ops {
            let scope_id = op_scope_id(op);
            apply_op(&mut disk_scopes, op);
            touched_scopes.push(scope_id);
        }

        let cap = max_entries.max(1);
        for scope_id in touched_scopes {
            if let Some(scope) = disk_scopes.get_mut(&scope_id) {
                prune_scope_trees(scope, cap);
            }
            prune_declared_input_scopes(&mut disk_scopes, &scope_id, cap);
        }

        let payload = DiskTreeResults {
            version: TREE_RESULTS_SCHEMA_VERSION,
            scopes: disk_scopes,
        };

        let bytes =
            serde_json::to_vec_pretty(&payload).map_err(|e| BivvyError::ConfigValidationError {
                message: format!("Failed to serialize tree results: {e}"),
            })?;

        crate::sys::write_atomic(&self.path, &bytes)?;

        self.scopes = payload.scopes;
        self.dirty_ops.clear();
        Ok(())
    }
}

/// Inputs used to compute a deterministic [`StepResultKey`].
pub struct KeyComputeInputs<'a> {
    /// The resolved step being evaluated.
    pub step: &'a ResolvedStep,
    /// Effective input globs for this step (including any workflow override).
    pub input_files: &'a [String],
    /// Inputs the step declares under `result_key`, if any.
    pub declared_inputs: Option<&'a DeclaredKeyInputs>,
    /// Repository state settings controlling key dimensions.
    pub state_settings: &'a StateSettings,
    /// Project root directory for executing any configured `key.commands`.
    pub project_root: &'a Path,
    /// Interpolation context for resolving step commands, hooks, and key commands.
    pub interpolation: &'a InterpolationContext,
    /// Merged YAML base environment (settings + workflow).
    pub step_base_env: &'a HashMap<String, String>,
    /// Parent process environment (used only for variables listed in `key.env`).
    pub process_env: &'a HashMap<String, String>,
    /// Active workflow name, or `None` for direct `--step` runs.
    pub workflow_name: Option<&'a str>,
    /// Active Bivvy environment name, if resolved.
    pub active_environment: Option<&'a str>,
    /// Optional platform override (defaults to [`current_platform`]).
    pub platform_override: Option<&'a str>,
}

/// Compute a step's [`StepResultKey`] according to `settings.state.key` and the step's `result_key`.
///
/// Returns `None` if any command listed in either one fails
/// to execute or exits non-zero, ensuring the step runs rather than falsely reusing
/// a stale result.
pub fn compute_step_result_key(inputs: &KeyComputeInputs<'_>) -> Option<StepResultKey> {
    let key_cfg = &inputs.state_settings.key;

    let platform = if key_cfg.platform {
        Some(
            inputs
                .platform_override
                .map(str::to_string)
                .unwrap_or_else(current_platform),
        )
    } else {
        None
    };

    let environment = if key_cfg.environment {
        Some(inputs.active_environment.unwrap_or("default").to_string())
    } else {
        None
    };

    let workflow = if key_cfg.workflow {
        inputs.workflow_name.map(str::to_string)
    } else {
        None
    };

    let settings_hash = if key_cfg.includes_settings_hash() {
        Some(compute_settings_hash(inputs)?)
    } else {
        None
    };

    let declared_inputs_hash = match inputs.declared_inputs {
        Some(declared) => Some(declared.fingerprint(inputs.project_root)?),
        None => None,
    };

    Some(StepResultKey {
        step: inputs.step.name.clone(),
        platform,
        settings_hash,
        environment,
        workflow,
        declared_inputs_hash,
    })
}

fn compute_settings_hash(inputs: &KeyComputeInputs<'_>) -> Option<String> {
    let key_cfg = &inputs.state_settings.key;
    let step_ctx = inputs.interpolation.with_step_inputs(&inputs.step.inputs);
    let mut hasher = Sha256::new();

    if key_cfg.settings {
        let resolved_cmd = interpolate_if_needed(&inputs.step.execution.command, &step_ctx);
        hash_field(&mut hasher, b"command", Some(&resolved_cmd));
        hash_field(
            &mut hasher,
            b"requires_sudo",
            Some(if inputs.step.execution.requires_sudo {
                "true"
            } else {
                "false"
            }),
        );

        let env_file_str = inputs
            .step
            .env_vars
            .env_file
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        hash_field(&mut hasher, b"env_file", env_file_str.as_deref());

        let before_hooks: Vec<String> = inputs
            .step
            .hooks
            .before
            .iter()
            .map(|h| interpolate_if_needed(h, &step_ctx))
            .collect();
        hash_list(&mut hasher, b"before", &before_hooks);

        let after_hooks: Vec<String> = inputs
            .step
            .hooks
            .after
            .iter()
            .map(|h| interpolate_if_needed(h, &step_ctx))
            .collect();
        hash_list(&mut hasher, b"after", &after_hooks);

        let mut yaml_env: BTreeMap<&str, &str> = BTreeMap::new();
        for (k, v) in inputs.step_base_env {
            yaml_env.insert(k.as_str(), v.as_str());
        }
        for (k, v) in &inputs.step.env_vars.env {
            yaml_env.insert(k.as_str(), v.as_str());
        }
        hash_len(&mut hasher, b"yaml_env", yaml_env.len());
        for (k, v) in yaml_env {
            hash_field(&mut hasher, b"ek", Some(k));
            hash_field(&mut hasher, b"ev", Some(v));
        }

        hash_list(&mut hasher, b"input_files", inputs.input_files);
    }

    if !key_cfg.env.is_empty() {
        let mut sorted_vars: Vec<&str> = key_cfg.env.iter().map(String::as_str).collect();
        sorted_vars.sort_unstable();
        sorted_vars.dedup();
        hash_len(&mut hasher, b"key_env", sorted_vars.len());
        for var_name in sorted_vars {
            let value = inputs
                .process_env
                .get(var_name)
                .or_else(|| inputs.step.env_vars.env.get(var_name))
                .or_else(|| inputs.step_base_env.get(var_name))
                .map(String::as_str);
            hash_field(&mut hasher, b"kname", Some(var_name));
            hash_field(&mut hasher, b"kval", value);
        }
    }

    if !key_cfg.commands.is_empty() {
        hash_len(&mut hasher, b"key_commands", key_cfg.commands.len());
        for raw_cmd in &key_cfg.commands {
            let resolved = interpolate_if_needed(raw_cmd, &step_ctx);
            let stdout = run_key_command(&resolved, raw_cmd, inputs.project_root)?;
            hash_field(&mut hasher, b"kcmd", Some(&resolved));
            hash_field(&mut hasher, b"kout", Some(&stdout));
        }
    }

    Some(hex::encode(hasher.finalize()))
}

fn run_key_command(command: &str, configured: &str, project_root: &Path) -> Option<String> {
    let output = key_command_output(command, configured, project_root, &HashMap::new())?;
    Some(String::from_utf8_lossy(&output).trim().to_string())
}

/// Run a key command and return its raw standard output.
///
/// `configured` is the command as written in the config. Warnings show it instead
/// of `command`, which can contain interpolated secrets.
pub(super) fn key_command_output(
    command: &str,
    configured: &str,
    project_root: &Path,
    extra_env: &HashMap<String, String>,
) -> Option<Vec<u8>> {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };

    let output = cmd
        .current_dir(project_root)
        .envs(extra_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        tracing::warn!("Key command '{configured}' exited with non-zero status");
        return None;
    }

    Some(output.stdout)
}

fn read_disk_scopes(path: &Path) -> HashMap<String, StepScopeData> {
    let Ok(content) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    match serde_json::from_str::<DiskTreeResults>(&content) {
        Ok(disk) => disk.scopes,
        Err(err) => {
            tracing::warn!(
                "Ignoring unreadable tree results file {}: {err}",
                path.display()
            );
            HashMap::new()
        }
    }
}

fn op_scope_id(op: &PendingTreeOp) -> String {
    match op {
        PendingTreeOp::RecordPass { key, .. }
        | PendingTreeOp::RecordFailure { key, .. }
        | PendingTreeOp::PromoteBaseline { key, .. } => key.scope_id(),
    }
}

fn apply_op(scopes: &mut HashMap<String, StepScopeData>, op: &PendingTreeOp) {
    match op {
        PendingTreeOp::RecordPass {
            key,
            tree,
            entry,
            baseline,
        } => {
            let scope = scopes
                .entry(key.scope_id())
                .or_insert_with(|| StepScopeData {
                    key: key.clone(),
                    baseline: None,
                    trees: HashMap::new(),
                });
            scope.trees.insert(tree.clone(), entry.clone());
            if let Some(base) = baseline {
                scope.baseline = Some(base.clone());
            }
        }
        PendingTreeOp::RecordFailure { key, tree, entry } => {
            let scope = scopes
                .entry(key.scope_id())
                .or_insert_with(|| StepScopeData {
                    key: key.clone(),
                    baseline: None,
                    trees: HashMap::new(),
                });
            scope.trees.insert(tree.clone(), entry.clone());
        }
        PendingTreeOp::PromoteBaseline { key, baseline } => {
            let scope = scopes
                .entry(key.scope_id())
                .or_insert_with(|| StepScopeData {
                    key: key.clone(),
                    baseline: None,
                    trees: HashMap::new(),
                });
            scope
                .trees
                .entry(baseline.tree.clone())
                .or_insert_with(|| TreeResultEntry {
                    outcome: TreeStepOutcome::Passed,
                    recorded_at: baseline.recorded_at,
                    duration_ms: baseline.duration_ms,
                    exit_code: Some(0),
                    inputs_hash: None,
                });
            scope.baseline = Some(baseline.clone());
        }
    }
}

fn prune_scope_trees(scope: &mut StepScopeData, max_entries: usize) {
    if scope.trees.len() <= max_entries {
        return;
    }

    let baseline_tree = scope.baseline.as_ref().map(|b| b.tree.clone());
    let latest_declared_tree = scope
        .key
        .declared_inputs_hash
        .as_ref()
        .and_then(|_| latest_entry(scope.trees.iter()))
        .map(|(tree, _)| tree.clone());
    let mut ranked: Vec<(String, DateTime<Utc>)> = scope
        .trees
        .iter()
        .filter(|(tree, _)| {
            baseline_tree.as_ref() != Some(*tree) && latest_declared_tree.as_ref() != Some(*tree)
        })
        .map(|(tree, entry)| (tree.clone(), entry.recorded_at))
        .collect();

    ranked.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let excess = scope.trees.len().saturating_sub(max_entries);
    for (tree, _) in ranked.into_iter().take(excess) {
        scope.trees.remove(&tree);
    }
}

fn latest_entry<'a>(
    entries: impl Iterator<Item = (&'a String, &'a TreeResultEntry)>,
) -> Option<(&'a String, &'a TreeResultEntry)> {
    entries.max_by(|(tree_a, entry_a), (tree_b, entry_b)| {
        entry_a
            .recorded_at
            .cmp(&entry_b.recorded_at)
            .then_with(|| tree_a.cmp(tree_b))
    })
}

fn short_oid(oid: &str) -> &str {
    oid.get(..12).unwrap_or(oid)
}

pub(super) fn hash_len(hasher: &mut Sha256, tag: &[u8], len: usize) {
    hasher.update(tag);
    hasher.update(b":");
    hasher.update((len as u64).to_le_bytes());
}

pub(super) fn hash_field(hasher: &mut Sha256, tag: &[u8], value: Option<&str>) {
    match value {
        Some(v) => hash_bytes(hasher, tag, v.as_bytes()),
        None => {
            hasher.update(tag);
            hasher.update(b":0");
        }
    }
}

pub(super) fn hash_bytes(hasher: &mut Sha256, tag: &[u8], value: &[u8]) {
    hasher.update(tag);
    hasher.update(b":1:");
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn hash_list(hasher: &mut Sha256, tag: &[u8], items: &[String]) {
    hash_len(hasher, tag, items.len());
    for item in items {
        hash_field(hasher, b"i", Some(item.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::super::git_tree::test_support::init_sample_repo;
    use super::*;
    use crate::config::{ResultKeyConfig, StateMode};
    use crate::steps::{
        ResolvedBehavior, ResolvedEnvironmentVars, ResolvedExecution, ResolvedHooks,
        ResolvedOutput, ResolvedScoping,
    };
    use tempfile::TempDir;

    fn sample_step(name: &str, command: &str, input_files: Vec<String>) -> ResolvedStep {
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
                input_files,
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
    fn evaluate_covers_baseline_diff_exact_tree_and_failure_never_passes() {
        let temp = TempDir::new().unwrap();
        let repo_dir = temp.path().join("repo");
        fs::create_dir_all(&repo_dir).unwrap();
        init_sample_repo(&repo_dir);

        let store_path = temp.path().join("results.json");
        let mut store = TreeResultStore::load(store_path.clone());
        let key = StepResultKey {
            step: "rust-tests".to_string(),
            platform: Some("macos-aarch64".to_string()),
            settings_hash: Some("hash1".to_string()),
            environment: None,
            workflow: None,
            declared_inputs_hash: None,
        };
        let inputs = vec!["src/**".to_string()];

        let base_tree = super::super::git_tree::capture_worktree_tree(&repo_dir).unwrap();
        assert_eq!(
            store.evaluate_step(&key, &base_tree, &inputs, &repo_dir, None),
            TreeEvaluation::NoBaseline
        );

        store.record_pass(
            &key,
            base_tree.clone(),
            Duration::from_millis(50),
            Some(0),
            Some("main".to_string()),
        );
        store.save(500).unwrap();

        let reloaded = TreeResultStore::load(store_path.clone());
        assert!(matches!(
            reloaded.evaluate_step(&key, &base_tree, &inputs, &repo_dir, None),
            TreeEvaluation::PassedExactTree { .. }
        ));

        fs::write(repo_dir.join("docs/readme.md"), "v2\n").unwrap();
        let docs_only_tree = super::super::git_tree::capture_worktree_tree(&repo_dir).unwrap();
        assert!(matches!(
            reloaded.evaluate_step(&key, &docs_only_tree, &inputs, &repo_dir, None),
            TreeEvaluation::PassedUnchangedInputs { .. }
        ));

        fs::write(repo_dir.join("src/lib.rs"), "pub fn v2() {}\n").unwrap();
        let src_changed_tree = super::super::git_tree::capture_worktree_tree(&repo_dir).unwrap();
        assert!(matches!(
            reloaded.evaluate_step(&key, &src_changed_tree, &inputs, &repo_dir, None),
            TreeEvaluation::InputsChanged { .. }
        ));

        let mut store = TreeResultStore::load(store_path.clone());
        store.record_failure(
            &key,
            src_changed_tree.clone(),
            Duration::from_millis(10),
            Some(1),
        );
        store.save(500).unwrap();

        let reloaded = TreeResultStore::load(store_path.clone());
        let eval_failed = reloaded.evaluate_step(&key, &src_changed_tree, &inputs, &repo_dir, None);
        assert!(!eval_failed.is_passed());
        assert!(matches!(
            eval_failed,
            TreeEvaluation::FailedExactTree { .. }
        ));
        assert_eq!(
            reloaded.baseline(&key).map(|b| b.tree.as_str()),
            Some(base_tree.as_str())
        );

        let mut store = TreeResultStore::load(store_path.clone());
        store.record_failure(
            &key,
            docs_only_tree.clone(),
            Duration::from_millis(5),
            Some(1),
        );
        store.save(500).unwrap();
        let reloaded = TreeResultStore::load(store_path.clone());
        let eval_failed_docs =
            reloaded.evaluate_step(&key, &docs_only_tree, &inputs, &repo_dir, None);
        assert!(!eval_failed_docs.is_passed());
        assert!(matches!(
            eval_failed_docs,
            TreeEvaluation::FailedExactTree { .. }
        ));

        let mut store = TreeResultStore::load(store_path.clone());
        store.record_failure(&key, base_tree.clone(), Duration::from_millis(5), Some(1));
        store.save(500).unwrap();
        let reloaded = TreeResultStore::load(store_path);
        assert_eq!(
            reloaded.baseline(&key).map(|b| b.tree.as_str()),
            Some(base_tree.as_str())
        );
        let eval_failed_base = reloaded.evaluate_step(&key, &base_tree, &inputs, &repo_dir, None);
        assert!(!eval_failed_base.is_passed());
        assert!(matches!(
            eval_failed_base,
            TreeEvaluation::FailedExactTree { .. }
        ));
    }

    #[test]
    fn key_isolation_respects_platform_settings_environment_workflow_env_and_commands() {
        let temp = TempDir::new().unwrap();
        let step_a = sample_step("test", "cargo test", vec!["src/**".to_string()]);
        let step_b = sample_step(
            "test",
            "cargo test --all-features",
            vec!["src/**".to_string()],
        );
        let interp = InterpolationContext::new();
        let base_env = HashMap::new();
        let mut proc_env = HashMap::new();

        let settings = StateSettings {
            mode: StateMode::Tree,
            baseline_branch: "main".to_string(),
            max_entries: None,
            key: ResultKeyConfig {
                platform: true,
                settings: true,
                environment: true,
                workflow: true,
                env: vec!["RUSTFLAGS".to_string()],
                commands: vec!["printf tool-v1".to_string()],
            },
        };

        let k1 = compute_step_result_key(&KeyComputeInputs {
            step: &step_a,
            input_files: &step_a.execution.input_files,
            declared_inputs: None,
            state_settings: &settings,
            project_root: temp.path(),
            interpolation: &interp,
            step_base_env: &base_env,
            process_env: &proc_env,
            workflow_name: Some("ci"),
            active_environment: Some("development"),
            platform_override: Some("macos-aarch64"),
        })
        .unwrap();

        let k_other_platform = compute_step_result_key(&KeyComputeInputs {
            step: &step_a,
            input_files: &step_a.execution.input_files,
            declared_inputs: None,
            state_settings: &settings,
            project_root: temp.path(),
            interpolation: &interp,
            step_base_env: &base_env,
            process_env: &proc_env,
            workflow_name: Some("ci"),
            active_environment: Some("development"),
            platform_override: Some("linux-x86_64"),
        })
        .unwrap();
        assert_ne!(k1.scope_id(), k_other_platform.scope_id());

        let k_other_cmd = compute_step_result_key(&KeyComputeInputs {
            step: &step_b,
            input_files: &step_b.execution.input_files,
            declared_inputs: None,
            state_settings: &settings,
            project_root: temp.path(),
            interpolation: &interp,
            step_base_env: &base_env,
            process_env: &proc_env,
            workflow_name: Some("ci"),
            active_environment: Some("development"),
            platform_override: Some("macos-aarch64"),
        })
        .unwrap();
        assert_ne!(k1.scope_id(), k_other_cmd.scope_id());

        proc_env.insert("RUSTFLAGS".to_string(), "-D warnings".to_string());
        let k_with_env = compute_step_result_key(&KeyComputeInputs {
            step: &step_a,
            input_files: &step_a.execution.input_files,
            declared_inputs: None,
            state_settings: &settings,
            project_root: temp.path(),
            interpolation: &interp,
            step_base_env: &base_env,
            process_env: &proc_env,
            workflow_name: Some("ci"),
            active_environment: Some("development"),
            platform_override: Some("macos-aarch64"),
        })
        .unwrap();
        assert_ne!(k1.scope_id(), k_with_env.scope_id());

        let failing_settings = StateSettings {
            mode: StateMode::Tree,
            key: ResultKeyConfig {
                commands: vec!["exit 1".to_string()],
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(compute_step_result_key(&KeyComputeInputs {
            step: &step_a,
            input_files: &step_a.execution.input_files,
            declared_inputs: None,
            state_settings: &failing_settings,
            project_root: temp.path(),
            interpolation: &interp,
            step_base_env: &base_env,
            process_env: &proc_env,
            workflow_name: Some("ci"),
            active_environment: Some("development"),
            platform_override: None,
        })
        .is_none());
    }

    #[test]
    fn scope_id_without_declared_inputs_keeps_matching_already_recorded_results() {
        let key = StepResultKey {
            step: "lint".to_string(),
            platform: Some("linux-x86_64".to_string()),
            settings_hash: Some("abc".to_string()),
            environment: None,
            workflow: None,
            declared_inputs_hash: None,
        };
        assert_eq!(
            key.scope_id(),
            "d4a632055524ebbc8b87628e09227fe7debce0b0172154a8fadf3f7bcafdcc35"
        );
        assert!(!serde_json::to_string(&key)
            .unwrap()
            .contains("declared_inputs_hash"));

        let declared = StepResultKey {
            declared_inputs_hash: Some("def".to_string()),
            ..key.clone()
        };
        assert_ne!(declared.scope_id(), key.scope_id());
    }

    #[test]
    fn declared_inputs_evaluation_follows_the_latest_result_on_any_tree() {
        let mut store = TreeResultStore::empty();
        let key = StepResultKey {
            step: "review".to_string(),
            platform: None,
            settings_hash: None,
            environment: None,
            workflow: None,
            declared_inputs_hash: Some("diff".to_string()),
        };
        assert_eq!(
            store.evaluate_declared_inputs(&key, "tree-a"),
            TreeEvaluation::NoBaseline
        );

        store.record_pass(&key, "tree-a".to_string(), Duration::ZERO, Some(0), None);
        assert!(matches!(
            store.evaluate_declared_inputs(&key, "tree-a"),
            TreeEvaluation::PassedExactTree { .. }
        ));
        assert!(matches!(
            store.evaluate_declared_inputs(&key, "tree-b"),
            TreeEvaluation::PassedMatchingInputs { .. }
        ));

        std::thread::sleep(Duration::from_millis(2));
        store.record_failure(&key, "tree-b".to_string(), Duration::ZERO, Some(1));
        for tree in ["tree-a", "tree-b", "tree-c"] {
            assert!(!store.evaluate_declared_inputs(&key, tree).is_passed());
        }
    }

    #[test]
    fn pruning_keeps_the_latest_failure_of_a_step_with_declared_inputs() {
        let temp = TempDir::new().unwrap();
        let mut store = TreeResultStore::load(temp.path().join("results.json"));
        let key = StepResultKey {
            step: "review".to_string(),
            platform: None,
            settings_hash: None,
            environment: None,
            workflow: None,
            declared_inputs_hash: Some("diff".to_string()),
        };

        store.record_pass(
            &key,
            "main-tree".to_string(),
            Duration::ZERO,
            Some(0),
            Some("main".to_string()),
        );
        store.save(1).unwrap();
        std::thread::sleep(Duration::from_millis(2));
        store.record_failure(&key, "branch-tree".to_string(), Duration::ZERO, Some(1));
        store.save(1).unwrap();

        assert!(matches!(
            store.evaluate_declared_inputs(&key, "main-tree"),
            TreeEvaluation::FailedExactTree { .. }
        ));
    }

    #[test]
    fn concurrent_saves_preserve_all_worktree_results_and_corrupt_file_recovers() {
        use std::sync::{Arc, Barrier};

        let temp = TempDir::new().unwrap();
        let store_path = Arc::new(temp.path().join("results.json"));
        fs::write(&*store_path, "{corrupt json").unwrap();

        let empty_on_corrupt = TreeResultStore::load((*store_path).clone());
        let key = StepResultKey {
            step: "lint".to_string(),
            platform: Some("macos-aarch64".to_string()),
            settings_hash: Some("abc".to_string()),
            environment: None,
            workflow: None,
            declared_inputs_hash: None,
        };
        assert!(empty_on_corrupt.baseline(&key).is_none());

        let threads = 6;
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::new();
        for tid in 0..threads {
            let p = Arc::clone(&store_path);
            let b = Arc::clone(&barrier);
            let k = key.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                let mut store = TreeResultStore::load((*p).clone());
                store.record_pass(
                    &k,
                    format!("{tid:040x}"),
                    Duration::from_millis(tid as u64),
                    Some(0),
                    None,
                );
                store.save(500).unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let reloaded = TreeResultStore::load((*store_path).clone());
        for tid in 0..threads {
            let entry = reloaded
                .tree_entry(&key, &format!("{tid:040x}"))
                .expect("concurrent entry preserved");
            assert_eq!(entry.outcome, TreeStepOutcome::Passed);
        }
    }

    #[test]
    fn pruning_preserves_baseline_and_newest_entries() {
        let temp = TempDir::new().unwrap();
        let store_path = temp.path().join("results.json");
        let mut store = TreeResultStore::load(store_path.clone());
        let key = StepResultKey {
            step: "test".to_string(),
            platform: Some("linux-x86_64".to_string()),
            settings_hash: Some("s1".to_string()),
            environment: None,
            workflow: None,
            declared_inputs_hash: None,
        };

        store.record_pass(
            &key,
            "0000000000000000000000000000000000000001".to_string(),
            Duration::from_millis(1),
            Some(0),
            Some("main".to_string()),
        );
        for i in 2..=6u32 {
            store.record_pass(
                &key,
                format!("{i:040x}"),
                Duration::from_millis(1),
                Some(0),
                None,
            );
        }
        store.save(3).unwrap();

        let reloaded = TreeResultStore::load(store_path);
        assert!(reloaded
            .tree_entry(&key, "0000000000000000000000000000000000000001")
            .is_some());
        let scope = reloaded.scopes.get(&key.scope_id()).unwrap();
        assert_eq!(scope.trees.len(), 3);
    }

    #[test]
    fn evaluate_matches_inputs_hash_after_non_input_edit_without_baseline() {
        let temp = TempDir::new().unwrap();
        let repo_dir = temp.path().join("repo");
        fs::create_dir_all(&repo_dir).unwrap();
        init_sample_repo(&repo_dir);

        let store_path = temp.path().join("results.json");
        let mut store = TreeResultStore::load(store_path.clone());
        let key = StepResultKey {
            step: "lint".to_string(),
            platform: Some("macos-aarch64".to_string()),
            settings_hash: Some("hash-lint".to_string()),
            environment: None,
            workflow: None,
            declared_inputs_hash: None,
        };
        let inputs = vec!["src/**".to_string()];

        let t1 = super::super::git_tree::capture_worktree_tree(&repo_dir).unwrap();
        let h1 = compute_inputs_hash(&repo_dir, &t1, &inputs, None);
        assert!(h1.is_some());

        store.record_pass_with_inputs(
            &key,
            t1.clone(),
            Duration::from_millis(20),
            Some(0),
            None,
            h1.clone(),
        );
        store.save(500).unwrap();

        fs::write(repo_dir.join("docs/readme.md"), "docs edit 1\n").unwrap();
        let t2 = super::super::git_tree::capture_worktree_tree(&repo_dir).unwrap();
        let reloaded = TreeResultStore::load(store_path.clone());
        let eval_docs = reloaded.evaluate_step(&key, &t2, &inputs, &repo_dir, None);
        assert!(eval_docs.is_passed());
        assert!(matches!(
            eval_docs,
            TreeEvaluation::PassedMatchingInputs { .. }
        ));

        fs::write(repo_dir.join("src/lib.rs"), "pub fn changed() {}\n").unwrap();
        let t3 = super::super::git_tree::capture_worktree_tree(&repo_dir).unwrap();
        let eval_src = reloaded.evaluate_step(&key, &t3, &inputs, &repo_dir, None);
        assert!(!eval_src.is_passed());

        fs::write(repo_dir.join("src/lib.rs"), "pub fn v1() {}\n").unwrap();
        fs::write(repo_dir.join("docs/readme.md"), "docs edit 2\n").unwrap();
        let t4 = super::super::git_tree::capture_worktree_tree(&repo_dir).unwrap();
        let h4 = compute_inputs_hash(&repo_dir, &t4, &inputs, None);
        assert_eq!(h4, h1);

        let mut store = TreeResultStore::load(store_path.clone());
        store.record_failure_with_inputs(&key, t4.clone(), Duration::from_millis(10), Some(1), h4);
        store.save(500).unwrap();

        fs::write(repo_dir.join("docs/readme.md"), "docs edit 3\n").unwrap();
        let t5 = super::super::git_tree::capture_worktree_tree(&repo_dir).unwrap();
        let reloaded_after_fail = TreeResultStore::load(store_path);
        assert!(!reloaded_after_fail
            .evaluate_step(&key, &t5, &inputs, &repo_dir, None)
            .is_passed());
    }
}
