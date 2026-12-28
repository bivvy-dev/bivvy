//! Unified check evaluation pipeline.
//!
//! All checks go through [`CheckEvaluator::evaluate`], which dispatches
//! to the appropriate check-type handler and produces a [`CheckResult`].
//!
//! The evaluator has access to:
//! - `project_root` — for resolving relative paths
//! - `interpolation` — for variable resolution in commands
//! - `snapshots` — for change check baseline reads during evaluation and baseline writes after execution
//!
//! It does NOT access the state store, UI, or gap checker.

use super::change::{compute_target_hash, evaluate_change, without_baseline, HashResult};
use super::change_target::{compares_own_inputs, effective_kind, unusable_settings};
use super::check_folder::CheckFolder;
use super::execution::evaluate_execution;
use super::input_scope::{evaluate_scope_comparison, InputScope, ScopeComparison};
use super::presence::{check_custom, evaluate_presence, infer_kind};
use super::{
    BaselineConfig, Check, CheckOutcome, CheckResult, OnChange, PresenceKind, SnapshotScope,
};
use crate::config::interpolation::{interpolate_if_needed, InterpolationContext};
use crate::snapshots::{
    SnapshotKey, SnapshotStore, ABSENT_TARGET, FIRST_RUN_BASELINE, LAST_RUN_BASELINE, NOT_COMPARED,
    UNFINISHED_RUN_BASELINE,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;

/// A single automatic change-check baseline captured before step execution starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedBaseline {
    key: SnapshotKey,
    baseline_name: String,
    hash: String,
    target: String,
    if_absent: bool,
    previous: Option<String>,
}

impl CapturedBaseline {
    /// Snapshot key identifying the step, scope, and check configuration.
    pub fn key(&self) -> &SnapshotKey {
        &self.key
    }

    /// Automatic baseline slot name (`_last_run` or `_first_run`).
    pub fn baseline_name(&self) -> &str {
        &self.baseline_name
    }

    /// Hash computed before the step started, or a marker when the target was missing
    /// or could not be compared.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// The configured target that was hashed, without the values of its variables.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Whether this baseline should only be recorded when absent (`first_run`).
    pub fn is_if_absent(&self) -> bool {
        self.if_absent
    }

    /// Return whether it replaces `existing`. A `first_run` baseline stays as it is, and
    /// a target that was never there is not recorded as missing.
    pub(crate) fn replaces(&self, existing: Option<&str>) -> bool {
        match existing {
            Some(existing) if self.if_absent => {
                existing == NOT_COMPARED && self.hash != ABSENT_TARGET
            }
            Some(_) => true,
            None => self.hash != ABSENT_TARGET,
        }
    }

    /// Return whether `existing` is removed without a new value: a `first_run` baseline
    /// that could not be compared, when the target is missing now.
    pub(crate) fn clears(&self, existing: Option<&str>) -> bool {
        self.if_absent && existing == Some(NOT_COMPARED) && self.hash == ABSENT_TARGET
    }

    /// Set the value it replaced.
    pub(crate) fn set_previous(&mut self, previous: Option<String>) {
        self.previous = previous;
    }
}

/// Set of automatic change-check baselines captured before a step starts.
///
/// Capturing baselines before the step command runs ensures edits made while a
/// long-running step executes never make the edited files count as passed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapturedBaselines {
    entries: Vec<CapturedBaseline>,
    is_saved: bool,
}

impl CapturedBaselines {
    /// Return whether no automatic baselines were captured.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Return the number of captured baselines.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return the captured baselines in declaration order.
    pub fn entries(&self) -> &[CapturedBaseline] {
        &self.entries
    }

    /// Keep only the baselines `is_saved` accepts, which are on disk from now on.
    pub(crate) fn keep_saved(&mut self, is_saved: impl FnMut(&mut CapturedBaseline) -> bool) {
        self.entries.retain_mut(is_saved);
        self.is_saved = true;
    }

    /// Forget all captured baselines, because they must not be recorded.
    pub fn discard(&mut self) {
        self.entries.clear();
    }

    /// Record all captured baselines in `snapshots`. Baselines that are on disk
    /// already are not saved again with it.
    pub fn record_into(&self, snapshots: &mut SnapshotStore) {
        for entry in &self.entries {
            let (hash, target) = (entry.hash.clone(), entry.target.clone());
            if self.is_saved {
                let previous = entry.previous.clone();
                snapshots.note_saved_baseline(
                    &entry.key,
                    &entry.baseline_name,
                    hash,
                    target,
                    previous,
                );
                continue;
            }
            let existing = snapshots.get_baseline(&entry.key, &entry.baseline_name);
            if !entry.replaces(existing.as_deref()) {
                continue;
            }
            if entry.if_absent && existing.is_none() {
                snapshots.record_baseline_if_absent(&entry.key, &entry.baseline_name, hash, target);
            } else {
                snapshots.record_baseline(&entry.key, &entry.baseline_name, hash, target);
            }
        }
    }
}

/// Capture automatic change-check baselines for `check` before a step starts.
///
/// Walks the check tree and hashes all `Change` leaves that use automatic
/// baselines (`each_run` or `first_run`), skipping named snapshots and git
/// baselines. A target that is missing or can't be compared is captured as such, so
/// that it counts as changed once it can be compared. Pass the returned [`CapturedBaselines`] to
/// [`CapturedBaselines::record_into`] after the step completes successfully.
pub fn capture_run_baselines<'a>(
    check: &Check,
    folder: impl Into<CheckFolder<'a>>,
    interpolation: &InterpolationContext,
    step_name: &str,
    workflow_name: Option<&str>,
) -> CapturedBaselines {
    let mut entries = Vec::new();
    capture_baselines_recursive(
        check,
        folder.into(),
        interpolation,
        step_name,
        workflow_name,
        &mut entries,
    );
    CapturedBaselines {
        entries,
        is_saved: false,
    }
}

fn capture_baselines_recursive(
    check: &Check,
    folder: CheckFolder<'_>,
    interpolation: &InterpolationContext,
    step_name: &str,
    workflow_name: Option<&str>,
    entries: &mut Vec<CapturedBaseline>,
) {
    match check {
        Check::Change {
            target,
            kind,
            baseline,
            baseline_snapshot,
            baseline_git,
            size_limit,
            scope,
            ..
        } => {
            if baseline_snapshot.is_some()
                || baseline_git.is_some()
                || compares_own_inputs(target, *kind, folder.project_root)
            {
                return;
            }

            let resolved_target = if *kind == super::ChangeKind::Command {
                interpolate_if_needed(target, interpolation)
            } else {
                target.to_string()
            };

            let hash = match compute_target_hash(&resolved_target, *kind, folder, size_limit) {
                HashResult::Ok(hash) => hash,
                HashResult::NotFound(_) | HashResult::Folder(_) => ABSENT_TARGET.to_string(),
                HashResult::SizeLimitExceeded { .. }
                | HashResult::Unreadable(_)
                | HashResult::Error(_) => NOT_COMPARED.to_string(),
            };

            let config_hash = check.config_hash();
            let baseline_name = resolve_baseline_name_for(baseline, None);
            let key = make_snapshot_key_for(step_name, workflow_name, scope, &config_hash);

            entries.push(CapturedBaseline {
                key,
                baseline_name,
                hash,
                target: target.clone(),
                if_absent: *baseline == BaselineConfig::FirstRun,
                previous: None,
            });
        }
        Check::All { checks, .. } | Check::Any { checks, .. } => {
            for c in checks {
                capture_baselines_recursive(
                    c,
                    folder,
                    interpolation,
                    step_name,
                    workflow_name,
                    entries,
                );
            }
        }
        _ => {}
    }
}

fn runs_command(check: &Check) -> bool {
    match check {
        Check::Presence { command, .. } => command.is_some(),
        Check::Change { kind, .. } => *kind == super::ChangeKind::Command,
        Check::Execution { .. } => true,
        Check::All { .. } | Check::Any { .. } => false,
    }
}

fn resolve_baseline_name_for(baseline: &BaselineConfig, baseline_snapshot: Option<&str>) -> String {
    if let Some(slug) = baseline_snapshot {
        slug.to_string()
    } else {
        match baseline {
            BaselineConfig::EachRun => LAST_RUN_BASELINE.to_string(),
            BaselineConfig::FirstRun => FIRST_RUN_BASELINE.to_string(),
        }
    }
}

fn make_snapshot_key_for(
    step_name: &str,
    workflow_name: Option<&str>,
    scope: &SnapshotScope,
    config_hash: &str,
) -> SnapshotKey {
    match scope {
        SnapshotScope::Project => SnapshotKey::project(step_name, config_hash),
        SnapshotScope::Workflow => match workflow_name {
            Some(wf_name) => SnapshotKey::workflow(step_name, wf_name, config_hash),
            None => SnapshotKey::project(step_name, config_hash),
        },
    }
}

/// The result of a check, with the results of the checks inside it.
#[derive(Debug, Clone)]
pub struct EvaluatedCheck {
    /// The result of the check itself.
    pub result: CheckResult,
    /// The results of an `all` or `any` group's checks, in configured order. Checks
    /// after the one that settled the group are not evaluated and have no entry.
    pub parts: Vec<EvaluatedCheck>,
    /// Whether a watched target is there but could not be compared, so no recorded
    /// result may take the place of this check. A group leaves this to its parts.
    pub blocks_history: bool,
}

/// Is told when a check has run a command, because the command may have changed files.
pub trait CommandObserver {
    /// Called after each command a check ran.
    fn command_ran(&self);
}

/// Unified check evaluator.
///
/// Evaluates any [`Check`] variant against the external world. This is the
/// single entry point for all check evaluation — presence, execution, change,
/// and combinators all go through [`evaluate`](Self::evaluate).
///
/// ```no_run
/// use bivvy::checks::evaluator::CheckEvaluator;
/// use bivvy::checks::Check;
/// use bivvy::config::interpolation::InterpolationContext;
/// use bivvy::snapshots::SnapshotStore;
/// use std::path::Path;
///
/// let interpolation = InterpolationContext::new();
/// let mut snapshots = SnapshotStore::new("/tmp/snapshots");
/// let mut evaluator = CheckEvaluator::new(
///     Path::new("/project"),
///     &interpolation,
///     &mut snapshots,
/// );
///
/// let check: Check = serde_yaml::from_str(r#"
///     type: presence
///     target: node_modules
/// "#).unwrap();
///
/// let result = evaluator.evaluate(&check);
/// println!("{}: {:?}", result.description, result.outcome);
/// ```
pub struct CheckEvaluator<'a> {
    project_root: &'a Path,
    interpolation: Cow<'a, InterpolationContext>,
    snapshots: &'a mut SnapshotStore,
    /// Step name for snapshot key construction. Set via [`with_step`](Self::with_step).
    step_name: Option<String>,
    /// Workflow name for workflow-scoped snapshot keys. Set via [`with_workflow`](Self::with_workflow).
    workflow_name: Option<String>,
    command_observer: Option<&'a dyn CommandObserver>,
    input_scope: Option<&'a dyn InputScope>,
    search_path: Option<String>,
}

impl<'a> CheckEvaluator<'a> {
    /// Create a new evaluator.
    pub fn new(
        project_root: &'a Path,
        interpolation: &'a InterpolationContext,
        snapshots: &'a mut SnapshotStore,
    ) -> Self {
        Self {
            project_root,
            interpolation: Cow::Borrowed(interpolation),
            snapshots,
            step_name: None,
            workflow_name: None,
            command_observer: None,
            input_scope: None,
            search_path: None,
        }
    }

    /// Set the PATH for the commands of checks. Without it, they use Bivvy's own.
    pub fn with_search_path(mut self, search_path: Option<String>) -> Self {
        self.search_path = search_path;
        self
    }

    fn folder(&self) -> CheckFolder<'_> {
        CheckFolder {
            project_root: self.project_root,
            search_path: self.search_path.as_deref(),
        }
    }

    /// Set who is told after a check ran a command.
    pub fn with_command_observer(mut self, observer: &'a dyn CommandObserver) -> Self {
        self.command_observer = Some(observer);
        self
    }

    /// Set the values of the step's template inputs, for commands that use them.
    pub fn with_step_inputs(mut self, inputs: &HashMap<String, String>) -> Self {
        if !inputs.is_empty() {
            self.interpolation = Cow::Owned(self.interpolation.with_step_inputs(inputs));
        }
        self
    }

    /// Set what compares the step's own inputs, for change checks on the project folder.
    pub fn with_input_scope(mut self, scope: &'a dyn InputScope) -> Self {
        self.input_scope = Some(scope);
        self
    }

    /// Set the step context for change check baseline lookups.
    ///
    /// Must be called before evaluating change checks that need snapshot
    /// store access. Without it, change checks are indeterminate because no
    /// baseline key can be constructed.
    ///
    /// The rest of the key comes from each change leaf's own
    /// [`Check::config_hash`], so the step name is the only context required.
    pub fn with_step(mut self, step_name: impl Into<String>) -> Self {
        self.step_name = Some(step_name.into());
        self
    }

    /// Set the workflow name for workflow-scoped snapshot keys.
    ///
    /// When a change check uses `scope: workflow`, the baseline is isolated
    /// per-workflow. This method sets the workflow name used to construct
    /// that scoped key.
    pub fn with_workflow(mut self, workflow_name: impl Into<String>) -> Self {
        self.workflow_name = Some(workflow_name.into());
        self
    }

    /// Evaluate a check and produce a result.
    ///
    /// Dispatches to the appropriate handler based on check type.
    /// Commands in execution and custom presence checks are interpolated
    /// if they contain `${variable}` references.
    pub fn evaluate(&mut self, check: &Check) -> CheckResult {
        self.evaluate_with_parts(check).result
    }

    /// Evaluate a check and keep the result of every check inside it.
    ///
    /// The result is the same as from [`evaluate`](Self::evaluate).
    pub fn evaluate_with_parts(&mut self, check: &Check) -> EvaluatedCheck {
        let mut blocks_history = false;
        let result = match check {
            Check::Presence {
                target,
                kind,
                command,
                ..
            } => {
                let (target, command) = (target.as_deref(), command.as_deref());
                match command.filter(|_| infer_kind(target, *kind, command) == PresenceKind::Custom)
                {
                    Some(command) => {
                        check_custom(&self.interpolate(command), command, self.folder())
                    }
                    None => evaluate_presence(target, *kind, command, self.folder()),
                }
            }
            Check::Execution {
                command,
                validation,
                ..
            } => {
                let resolved = self.interpolate(command);
                evaluate_execution(&resolved, command, *validation, self.folder())
            }
            change @ Check::Change { .. } => {
                let compared = self.evaluate_change(change);
                blocks_history = compared.blocks_history;
                compared.result
            }
            Check::All { checks, .. } => return self.evaluate_all(checks),
            Check::Any { checks, .. } => return self.evaluate_any(checks),
        };
        if let Some(observer) = self.command_observer.filter(|_| runs_command(check)) {
            observer.command_ran();
        }
        EvaluatedCheck {
            result,
            parts: Vec::new(),
            blocks_history,
        }
    }

    /// Evaluate a list of checks as an implicit `All` combinator.
    ///
    /// Useful when a step has multiple `checks` (plural) — the spec says
    /// a top-level list is implicitly `all`.
    pub fn evaluate_all_checks(&mut self, checks: &[Check]) -> CheckResult {
        self.evaluate_all(checks).result
    }

    /// Capture automatic change-check baselines before a step starts.
    ///
    /// Returns an empty [`CapturedBaselines`] if no step context was set via
    /// [`with_step`](Self::with_step).
    pub fn capture_run_baselines(&self, check: &Check) -> CapturedBaselines {
        let Some(step_name) = self.step_name.as_deref() else {
            return CapturedBaselines::default();
        };
        capture_run_baselines(
            check,
            self.folder(),
            &self.interpolation,
            step_name,
            self.workflow_name.as_deref(),
        )
    }

    /// Record previously captured pre-run baselines after successful execution.
    pub fn record_captured_baselines(&mut self, captured: &CapturedBaselines) {
        captured.record_into(self.snapshots);
    }

    /// Capture and record change-check baselines for a step.
    ///
    /// Walks the check tree and records the current target hash for all
    /// `Change` leaves that use automatic baselines (`_last_run` or
    /// `_first_run`). Skips named snapshots and git baselines.
    ///
    /// For `baseline: first_run`, the baseline is recorded only once, when no
    /// prior baseline exists for that key.
    ///
    /// Prefer calling [`capture_run_baselines`](Self::capture_run_baselines)
    /// before executing a step and
    /// [`record_captured_baselines`](Self::record_captured_baselines) once it
    /// completes so mid-run edits do not count as passed.
    pub fn record_run_baselines(&mut self, check: &Check) {
        let captured = self.capture_run_baselines(check);
        self.record_captured_baselines(&captured);
    }

    /// Interpolate a string if it contains variable references.
    fn interpolate(&self, input: &str) -> String {
        interpolate_if_needed(input, &self.interpolation)
    }

    /// Evaluate a change check. Expects `check` to be `Check::Change`.
    ///
    /// A target that is missing, or is a folder now, counts as changed when the baseline
    /// is a file, and has no verdict without one. A target that is there but can't be
    /// compared has no verdict and blocks history. It counts as changed once it can be
    /// compared again. The project folder stands for the step's own inputs.
    ///
    /// After a run that did not succeed there is no baseline, but a target that differs
    /// from what the run before it saw still counts as changed.
    ///
    /// The baseline is keyed by this leaf's own [`Check::config_hash`], so
    /// sibling change checks in the same step keep independent baselines and
    /// agree with the keys written by `bivvy snapshot capture`.
    fn evaluate_change(&mut self, check: &Check) -> Compared {
        let Check::Change {
            target,
            kind,
            on_change,
            require_step,
            size_limit,
            ..
        } = check
        else {
            unreachable!("evaluate_change called with non-Change check");
        };
        if compares_own_inputs(target, *kind, self.project_root) {
            return self.compare_own_inputs(check, on_change, require_step.as_deref());
        }

        let resolved_target = if *kind == super::ChangeKind::Command {
            self.interpolate(target)
        } else {
            target.to_string()
        };
        match compute_target_hash(&resolved_target, *kind, self.folder(), size_limit) {
            HashResult::Ok(hash) => Compared::usable(match self.has_changed(check, &hash) {
                Some(changed) => {
                    evaluate_change(target, changed, on_change, require_step.as_deref())
                }
                None => without_baseline(target),
            }),
            missing @ (HashResult::NotFound(_) | HashResult::Folder(_)) => {
                match self.has_changed(check, ABSENT_TARGET) {
                    Some(changed) => Compared::usable(evaluate_change(
                        target,
                        changed,
                        on_change,
                        require_step.as_deref(),
                    )),
                    None => without_hash(target, missing),
                }
            }
            failure => without_hash(target, failure),
        }
    }

    fn has_changed(&mut self, check: &Check, current: &str) -> Option<bool> {
        if let Some(baseline) = self.baseline_of(check) {
            return Some(baseline != current);
        }
        self.unfinished_run_baseline(check)
            .filter(|baseline| baseline != current)
            .map(|_| true)
    }

    fn unfinished_run_baseline(&mut self, check: &Check) -> Option<String> {
        match check {
            Check::Change {
                baseline: BaselineConfig::EachRun,
                baseline_snapshot: None,
                baseline_git: None,
                scope,
                ..
            } => self.get_snapshot_baseline(UNFINISHED_RUN_BASELINE, scope, &check.config_hash()),
            _ => None,
        }
    }

    fn compare_own_inputs(
        &self,
        check: &Check,
        on_change: &OnChange,
        require_step: Option<&str>,
    ) -> Compared {
        let unusable = unusable_settings(check, self.project_root);
        if !unusable.is_empty() {
            return Compared::blocking(CheckResult::indeterminate(
                format!(
                    "a change check on the project folder can't use {}",
                    unusable.join(", ")
                ),
                "The check compares the step's own inputs with its last run in this folder",
            ));
        }
        let comparison = self
            .input_scope
            .map_or(ScopeComparison::NoPassingRun, |scope| {
                scope.compare_with_last_run()
            });
        Compared {
            blocks_history: matches!(comparison, ScopeComparison::Unknown { .. }),
            result: evaluate_scope_comparison(&comparison, on_change, require_step),
        }
    }

    fn baseline_of(&mut self, check: &Check) -> Option<String> {
        let Check::Change {
            target,
            kind,
            baseline,
            baseline_snapshot,
            baseline_git,
            scope,
            ..
        } = check
        else {
            return None;
        };
        match baseline_git {
            Some(git_ref) => self.get_git_baseline(target, *kind, git_ref),
            None => {
                let name = resolve_baseline_name_for(baseline, baseline_snapshot.as_deref());
                self.get_snapshot_baseline(&name, scope, &check.config_hash())
            }
        }
    }

    /// Get a baseline hash from the snapshot store.
    fn get_snapshot_baseline(
        &mut self,
        baseline_name: &str,
        scope: &super::SnapshotScope,
        config_hash: &str,
    ) -> Option<String> {
        let key = self.make_snapshot_key(scope, config_hash)?;
        self.snapshots.get_baseline(&key, baseline_name)
    }

    fn get_git_baseline(
        &self,
        target: &str,
        kind: super::ChangeKind,
        git_ref: &str,
    ) -> Option<String> {
        match effective_kind(target, kind, self.project_root) {
            super::ChangeKind::File => self.get_git_file_baseline(target, git_ref),
            super::ChangeKind::Glob => self.get_git_glob_baseline(target, git_ref),
            super::ChangeKind::Command => None,
        }
    }

    fn resolve_git_tree(&self, git_ref: &str) -> Option<String> {
        let output = std::process::Command::new("git")
            .args([
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{}^{{tree}}", git_ref),
            ])
            .current_dir(self.project_root)
            .output()
            .ok()?;

        if !output.status.success() {
            return None;
        }

        let tree = String::from_utf8(output.stdout).ok()?;
        let trimmed = tree.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    fn normalize_git_relative_target(&self, target: &str) -> Option<String> {
        let rel = if Path::new(target).is_absolute() {
            Path::new(target)
                .strip_prefix(self.project_root)
                .ok()?
                .to_string_lossy()
                .into_owned()
        } else {
            target.to_string()
        };

        let mut normalized = rel.replace('\\', "/");
        while let Some(rest) = normalized.strip_prefix("./") {
            normalized = rest.to_string();
        }
        if normalized.is_empty() {
            None
        } else {
            Some(normalized)
        }
    }

    fn get_git_file_baseline(&self, target: &str, git_ref: &str) -> Option<String> {
        let tree = self.resolve_git_tree(git_ref)?;
        let rel = self.normalize_git_relative_target(target)?;
        let output = std::process::Command::new("git")
            .args(["cat-file", "blob", &format!("{}:./{}", tree, rel)])
            .current_dir(self.project_root)
            .output()
            .ok()?;

        if !output.status.success() {
            return None;
        }

        use sha2::{Digest, Sha256};
        let hash = Sha256::digest(&output.stdout);
        Some(format!("sha256:{}", hex::encode(hash)))
    }

    fn get_git_glob_baseline(&self, pattern: &str, git_ref: &str) -> Option<String> {
        use sha2::{Digest, Sha256};
        use std::io::{BufRead, BufReader, Read, Write};
        use std::process::{Command, Stdio};

        let tree = self.resolve_git_tree(git_ref)?;
        let rel_pattern = self.normalize_git_relative_target(pattern)?;

        let ls_output = Command::new("git")
            .args(["ls-tree", "-r", "-z", &tree])
            .current_dir(self.project_root)
            .output()
            .ok()?;

        if !ls_output.status.success() {
            return None;
        }

        let mut matched: Vec<(String, String)> = Vec::new();
        for record in ls_output.stdout.split(|&b| b == 0) {
            if record.is_empty() {
                continue;
            }
            let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
                continue;
            };
            let Ok(meta) = std::str::from_utf8(&record[..tab_pos]) else {
                continue;
            };
            let Ok(path) = std::str::from_utf8(&record[tab_pos + 1..]) else {
                continue;
            };

            let mut parts = meta.split_whitespace();
            let (Some(mode), Some(obj_type), Some(oid)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };

            if obj_type != "blob" || (mode != "100644" && mode != "100755") {
                continue;
            }

            if crate::sys::glob_match_path(&rel_pattern, path) {
                matched.push((path.to_string(), oid.to_string()));
            }
        }

        if matched.is_empty() {
            return None;
        }

        matched.sort_by(|a, b| a.0.cmp(&b.0));

        let mut child = Command::new("git")
            .args(["cat-file", "--batch"])
            .current_dir(self.project_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let mut stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;

        std::thread::scope(|scope| {
            let oids: Vec<&str> = matched.iter().map(|(_, oid)| oid.as_str()).collect();
            let writer = scope.spawn(move || -> std::io::Result<()> {
                for oid in oids {
                    writeln!(stdin, "{}", oid)?;
                }
                stdin.flush()
            });

            let mut reader = BufReader::new(stdout);
            let mut hasher = Sha256::new();
            let mut header = String::new();
            let mut buf = [0u8; 8192];
            let mut ok = true;

            for (hash_key, expected_oid) in &matched {
                header.clear();
                match reader.read_line(&mut header) {
                    Ok(n) if n > 0 => {}
                    _ => {
                        ok = false;
                        break;
                    }
                }
                let mut parts = header.trim_end_matches(['\r', '\n']).split(' ');
                let (Some(oid), Some(obj_type), Some(size_str), None) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    ok = false;
                    break;
                };
                if oid != expected_oid || obj_type != "blob" {
                    ok = false;
                    break;
                }
                let Ok(mut remaining) = size_str.parse::<u64>() else {
                    ok = false;
                    break;
                };

                hasher.update(hash_key.as_bytes());
                while remaining > 0 {
                    let chunk_len = remaining.min(buf.len() as u64) as usize;
                    if reader.read_exact(&mut buf[..chunk_len]).is_err() {
                        ok = false;
                        break;
                    }
                    hasher.update(&buf[..chunk_len]);
                    remaining -= chunk_len as u64;
                }
                if !ok {
                    break;
                }

                let mut trailing_newline = [0u8; 1];
                if reader.read_exact(&mut trailing_newline).is_err() || trailing_newline[0] != b'\n'
                {
                    ok = false;
                    break;
                }
            }

            drop(reader);
            if !ok {
                let _ = child.kill();
            }
            let write_ok = writer.join().ok().and_then(|r| r.ok()).is_some();
            let wait_ok = child.wait().ok().is_some_and(|s| s.success());

            if ok && write_ok && wait_ok {
                Some(format!("sha256:{}", hex::encode(hasher.finalize())))
            } else {
                None
            }
        })
    }

    /// Construct a snapshot key from the current step context.
    ///
    /// `config_hash` is the change leaf's own [`Check::config_hash`].
    fn make_snapshot_key(&self, scope: &SnapshotScope, config_hash: &str) -> Option<SnapshotKey> {
        let step_name = self.step_name.as_deref()?;
        Some(make_snapshot_key_for(
            step_name,
            self.workflow_name.as_deref(),
            scope,
            config_hash,
        ))
    }

    /// Evaluate an `All` combinator.
    ///
    /// All checks must pass. Short-circuits on first failure.
    /// If any check is indeterminate and none failed, the result is indeterminate.
    fn evaluate_all(&mut self, checks: &[Check]) -> EvaluatedCheck {
        if checks.is_empty() {
            return EvaluatedCheck {
                result: CheckResult::passed("No checks to evaluate (all vacuously true)"),
                parts: Vec::new(),
                blocks_history: false,
            };
        }

        let mut parts = Vec::new();
        let mut indeterminate_reason = None;

        for check in checks {
            let part = self.evaluate_with_parts(check);
            let result = part.result.clone();
            parts.push(part);

            match result.outcome {
                CheckOutcome::Failed => {
                    return EvaluatedCheck {
                        result: CheckResult {
                            outcome: CheckOutcome::Failed,
                            description: format!("All: {} failed", result.description),
                            details: result.details,
                        },
                        parts,
                        blocks_history: false,
                    };
                }
                CheckOutcome::Indeterminate(reason) => indeterminate_reason = Some(reason),
                CheckOutcome::Passed => {}
            }
        }

        let descriptions = join_descriptions(&parts);
        let result = match indeterminate_reason {
            Some(reason) => {
                CheckResult::indeterminate(format!("All: indeterminate ({descriptions})"), reason)
            }
            None => CheckResult::passed(format!("All passed: {descriptions}")),
        };
        EvaluatedCheck {
            result,
            parts,
            blocks_history: false,
        }
    }

    /// Evaluate an `Any` combinator.
    ///
    /// At least one check must pass. Short-circuits on first pass.
    ///
    /// Disjunction precedence is `Passed > Indeterminate > Failed`: the result
    /// is only `Failed` when every branch actually failed. If nothing passed but
    /// at least one branch was indeterminate, the combinator is indeterminate,
    /// because a branch that gave no answer could have been the one that passed.
    fn evaluate_any(&mut self, checks: &[Check]) -> EvaluatedCheck {
        if checks.is_empty() {
            return EvaluatedCheck {
                result: CheckResult::failed(
                    "No checks to evaluate (any vacuously false)",
                    "At least one check required",
                ),
                parts: Vec::new(),
                blocks_history: false,
            };
        }

        let mut parts = Vec::new();
        let mut last_details = None;
        let mut indeterminate_reason = None;

        for check in checks {
            let part = self.evaluate_with_parts(check);
            let result = part.result.clone();
            parts.push(part);

            match result.outcome {
                CheckOutcome::Passed => {
                    return EvaluatedCheck {
                        result: CheckResult::passed(format!("Any: {} passed", result.description)),
                        parts,
                        blocks_history: false,
                    };
                }
                CheckOutcome::Indeterminate(reason) => indeterminate_reason = Some(reason),
                CheckOutcome::Failed => {}
            }
            last_details = result.details;
        }

        let descriptions = join_descriptions(&parts);
        let result = match indeterminate_reason {
            Some(reason) => {
                CheckResult::indeterminate(format!("Any: indeterminate ({descriptions})"), reason)
            }
            None => CheckResult {
                outcome: CheckOutcome::Failed,
                description: format!("Any: none passed ({descriptions})"),
                details: last_details,
            },
        };
        EvaluatedCheck {
            result,
            parts,
            blocks_history: false,
        }
    }
}

struct Compared {
    result: CheckResult,
    blocks_history: bool,
}

impl Compared {
    fn usable(result: CheckResult) -> Self {
        Self {
            result,
            blocks_history: false,
        }
    }

    fn blocking(result: CheckResult) -> Self {
        Self {
            result,
            blocks_history: true,
        }
    }
}

fn without_hash(target: &str, failure: HashResult) -> Compared {
    let no_verdict = format!("{target} could not be hashed, so no change verdict is available");
    match failure {
        HashResult::SizeLimitExceeded { actual, limit } => {
            let megabytes = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
            Compared::blocking(CheckResult::indeterminate_with_details(
                format!(
                    "Change target '{target}' exceeds size limit ({:.1} MB > {:.1} MB)",
                    megabytes(actual),
                    megabytes(limit)
                ),
                no_verdict,
                "Narrow the target or increase size_limit",
            ))
        }
        HashResult::Unreadable(message) => {
            Compared::blocking(CheckResult::indeterminate_with_details(
                format!("{target} could not be read"),
                no_verdict,
                message,
            ))
        }
        HashResult::Error(message) => Compared::blocking(CheckResult::indeterminate_with_details(
            format!("Error hashing {target}"),
            no_verdict,
            message,
        )),
        HashResult::Folder(message) => Compared::usable(CheckResult::indeterminate_with_details(
            format!("{target} is a folder, which can't be compared"),
            no_verdict,
            message,
        )),
        HashResult::NotFound(message) => Compared::usable(CheckResult::indeterminate_with_details(
            format!("{target} not found"),
            format!("{target} does not exist, so there is nothing to compare"),
            message,
        )),
        HashResult::Ok(_) => Compared::usable(CheckResult::indeterminate(target, no_verdict)),
    }
}

fn join_descriptions(parts: &[EvaluatedCheck]) -> String {
    parts
        .iter()
        .map(|part| part.result.description.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::*;
    use std::fs;
    use tempfile::TempDir;

    fn make_context() -> InterpolationContext {
        InterpolationContext::new()
    }

    fn make_store(dir: &Path) -> SnapshotStore {
        SnapshotStore::new(dir)
    }

    #[derive(Default)]
    struct CountedCommands(std::cell::Cell<usize>);

    impl CommandObserver for CountedCommands {
        fn command_ran(&self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn observer_is_told_about_every_command_a_check_runs() {
        for (check, expected) in [
            ("{type: execution, command: git --version}", 1),
            ("{type: presence, kind: custom, command: git --version}", 1),
            ("{type: change, kind: command, target: git --version}", 1),
            ("{type: presence, kind: file, target: src}", 0),
            ("{type: presence, kind: binary, target: git}", 0),
            ("{type: change, target: Cargo.toml}", 0),
            (
                "{type: any, checks: [{type: execution, command: git no-such-command}, {type: all, checks: [{type: execution, command: git --version}]}]}",
                2,
            ),
            (
                "{type: any, checks: [{type: execution, command: git --version}, {type: execution, command: git --version}]}",
                1,
            ),
        ] {
            let temp = TempDir::new().unwrap();
            let context = make_context();
            let mut store = make_store(temp.path());
            let commands = CountedCommands::default();

            CheckEvaluator::new(temp.path(), &context, &mut store)
                .with_step("lint")
                .with_command_observer(&commands)
                .evaluate(&serde_yaml::from_str(check).unwrap());

            assert_eq!(commands.0.get(), expected, "{check}");
        }
    }

    #[test]
    fn evaluator_presence_file_exists() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("node_modules")).unwrap();
        fs::write(temp.path().join("node_modules/.keep"), "").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Presence {
            name: None,
            target: Some("node_modules".to_string()),
            kind: Some(PresenceKind::File),
            command: None,
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
        assert_eq!(result.description, "\u{2713} node_modules exists");
    }

    #[test]
    fn evaluator_presence_file_missing() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Presence {
            name: None,
            target: Some("missing_dir".to_string()),
            kind: Some(PresenceKind::File),
            command: None,
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(result.description.contains("not found"));
    }

    #[test]
    fn evaluator_presence_binary_found() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Presence {
            name: None,
            target: Some("sh".to_string()),
            kind: Some(PresenceKind::Binary),
            command: None,
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_presence_binary_missing() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Presence {
            name: None,
            target: Some("nonexistent_binary_xyz_99999".to_string()),
            kind: Some(PresenceKind::Binary),
            command: None,
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
    }

    #[test]
    fn evaluator_presence_custom_success() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Presence {
            name: None,
            target: None,
            kind: Some(PresenceKind::Custom),
            command: Some("exit 0".to_string()),
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_execution_success() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Execution {
            name: None,
            command: "exit 0".to_string(),
            validation: ValidationMode::Success,
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_execution_failure() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Execution {
            name: None,
            command: "exit 1".to_string(),
            validation: ValidationMode::Success,
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
    }

    #[test]
    fn evaluator_execution_truthy() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Execution {
            name: None,
            command: "echo hello".to_string(),
            validation: ValidationMode::Truthy,
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_execution_falsy() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Execution {
            name: None,
            command: "true".to_string(),
            validation: ValidationMode::Falsy,
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_execution_with_interpolation() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("target.txt"), "found").unwrap();

        let mut ctx = make_context();
        ctx.vars
            .insert("filename".to_string(), "target.txt".to_string());
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Execution {
            name: None,
            command: "test -f ${filename}".to_string(),
            validation: ValidationMode::Success,
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_presence_custom_with_interpolation() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("check_me.txt"), "here").unwrap();

        let mut ctx = make_context();
        ctx.vars
            .insert("check_file".to_string(), "check_me.txt".to_string());
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Presence {
            name: None,
            target: None,
            kind: Some(PresenceKind::Custom),
            command: Some("test -f ${check_file}".to_string()),
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_change_no_baseline_returns_indeterminate() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("Gemfile.lock"), "gem contents").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval =
            CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("bundle_install");

        let check = Check::Change {
            name: None,
            target: "Gemfile.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let result = eval.evaluate(&check);
        assert!(matches!(result.outcome, CheckOutcome::Indeterminate(_)));
        assert!(result.description.contains("No baseline"));
    }

    #[test]
    fn evaluator_change_with_matching_baseline_proceed_passes() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("Gemfile.lock"), "gem contents").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: "Gemfile.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let current_hash = match compute_target_hash(
            "Gemfile.lock",
            ChangeKind::File,
            temp.path(),
            &SizeLimit::default(),
        ) {
            HashResult::Ok(h) => h,
            _ => panic!("Expected hash"),
        };

        let key = SnapshotKey::project("bundle_install", check.config_hash());
        store.record_baseline(&key, "_last_run", current_hash, "Gemfile.lock".to_string());

        let mut eval =
            CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("bundle_install");

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
        assert!(result.description.contains("unchanged"));
    }

    #[test]
    fn evaluator_change_with_different_baseline_proceed_fails() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("Gemfile.lock"), "new contents").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: "Gemfile.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let key = SnapshotKey::project("bundle_install", check.config_hash());
        store.record_baseline(
            &key,
            "_last_run",
            "sha256:old_hash_value".to_string(),
            "Gemfile.lock".to_string(),
        );

        let mut eval =
            CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("bundle_install");

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(result.description.contains("changed"));
    }

    #[test]
    fn evaluator_change_on_change_fail_unchanged_passes() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join(".env.example"), "DB_HOST=localhost").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: ".env.example".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Fail,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let current_hash = match compute_target_hash(
            ".env.example",
            ChangeKind::File,
            temp.path(),
            &SizeLimit::default(),
        ) {
            HashResult::Ok(h) => h,
            _ => panic!("Expected hash"),
        };

        let key = SnapshotKey::project("validate_env", check.config_hash());
        store.record_baseline(&key, "_last_run", current_hash, ".env.example".to_string());

        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("validate_env");

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_change_on_change_fail_changed_fails() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join(".env.example"), "DB_HOST=localhost").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: ".env.example".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Fail,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let key = SnapshotKey::project("validate_env", check.config_hash());
        store.record_baseline(
            &key,
            "_last_run",
            "sha256:old_hash".to_string(),
            ".env.example".to_string(),
        );

        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("validate_env");

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(result.description.contains("changed unexpectedly"));
    }

    #[test]
    fn evaluator_change_on_change_require_is_indeterminate() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("Gemfile.lock"), "new gem contents").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: "Gemfile.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Require,
            require_step: Some("bundle_install".to_string()),
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let key = SnapshotKey::project("check_gemfile", check.config_hash());
        store.record_baseline(
            &key,
            "_last_run",
            "sha256:old_hash".to_string(),
            "Gemfile.lock".to_string(),
        );

        let mut eval =
            CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("check_gemfile");

        let result = eval.evaluate(&check);
        assert!(matches!(result.outcome, CheckOutcome::Indeterminate(_)));
        assert!(result.description.contains("bundle_install"));
    }

    #[test]
    fn evaluator_change_file_not_found() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("step");

        let check = Check::Change {
            name: None,
            target: "nonexistent.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(result.description.contains("not found"));
        assert!(
            matches!(result.outcome, CheckOutcome::Indeterminate(_)),
            "missing target must be Indeterminate, not Failed"
        );
    }

    #[test]
    fn evaluator_change_size_limit_exceeded() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("big.dat"), "x".repeat(200)).unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("step");

        let check = Check::Change {
            name: None,
            target: "big.dat".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::bytes(100),
            scope: SnapshotScope::Project,
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(result.description.contains("exceeds size limit"));
        assert!(
            matches!(result.outcome, CheckOutcome::Indeterminate(_)),
            "size limit exceeded must be Indeterminate, not Failed"
        );
    }

    #[test]
    fn evaluator_change_named_snapshot_baseline() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("Gemfile.lock"), "gem contents v2").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: "Gemfile.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: Some("v1.0".to_string()),
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let key = SnapshotKey::project("bundle_install", check.config_hash());
        store.capture_named(
            &key,
            "v1.0",
            "sha256:old_release_hash".to_string(),
            "Gemfile.lock".to_string(),
        );

        let mut eval =
            CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("bundle_install");

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
    }

    #[test]
    fn evaluator_change_without_step_context_returns_indeterminate() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("file.txt"), "content").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Change {
            name: None,
            target: "file.txt".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let result = eval.evaluate(&check);
        assert!(matches!(result.outcome, CheckOutcome::Indeterminate(_)));
    }

    #[test]
    fn evaluator_all_passes_when_all_pass() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("file.txt"), "content").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::All {
            name: None,
            checks: vec![
                Check::Presence {
                    name: None,
                    target: Some("file.txt".to_string()),
                    kind: Some(PresenceKind::File),
                    command: None,
                },
                Check::Execution {
                    name: None,
                    command: "exit 0".to_string(),
                    validation: ValidationMode::Success,
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
        assert!(result.description.contains("All passed"));
    }

    #[test]
    fn evaluator_all_fails_when_one_fails() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::All {
            name: None,
            checks: vec![
                Check::Presence {
                    name: None,
                    target: Some("missing.txt".to_string()),
                    kind: Some(PresenceKind::File),
                    command: None,
                },
                Check::Execution {
                    name: None,
                    command: "exit 0".to_string(),
                    validation: ValidationMode::Success,
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(result.description.contains("All:"));
        assert!(result.description.contains("failed"));
    }

    #[test]
    fn evaluator_all_short_circuits_on_failure() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::All {
            name: None,
            checks: vec![
                Check::Execution {
                    name: None,
                    command: "exit 1".to_string(),
                    validation: ValidationMode::Success,
                },
                Check::Execution {
                    name: None,
                    command: "sleep 10".to_string(),
                    validation: ValidationMode::Success,
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
    }

    #[test]
    fn evaluator_any_passes_when_one_passes() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("file.txt"), "content").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Any {
            name: None,
            checks: vec![
                Check::Presence {
                    name: None,
                    target: Some("missing.txt".to_string()),
                    kind: Some(PresenceKind::File),
                    command: None,
                },
                Check::Presence {
                    name: None,
                    target: Some("file.txt".to_string()),
                    kind: Some(PresenceKind::File),
                    command: None,
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
        assert!(result.description.contains("Any:"));
    }

    #[test]
    fn evaluator_any_fails_when_all_fail() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Any {
            name: None,
            checks: vec![
                Check::Presence {
                    name: None,
                    target: Some("missing1.txt".to_string()),
                    kind: Some(PresenceKind::File),
                    command: None,
                },
                Check::Presence {
                    name: None,
                    target: Some("missing2.txt".to_string()),
                    kind: Some(PresenceKind::File),
                    command: None,
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(result.description.contains("none passed"));
    }

    #[test]
    fn evaluator_any_short_circuits_on_pass() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Any {
            name: None,
            checks: vec![
                Check::Execution {
                    name: None,
                    command: "exit 0".to_string(),
                    validation: ValidationMode::Success,
                },
                Check::Execution {
                    name: None,
                    command: "sleep 10".to_string(),
                    validation: ValidationMode::Success,
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_nested_all_in_any() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("a.txt"), "a").unwrap();
        fs::write(temp.path().join("b.txt"), "b").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Any {
            name: None,
            checks: vec![
                Check::All {
                    name: None,
                    checks: vec![
                        Check::Presence {
                            name: None,
                            target: Some("missing1.txt".to_string()),
                            kind: Some(PresenceKind::File),
                            command: None,
                        },
                        Check::Presence {
                            name: None,
                            target: Some("missing2.txt".to_string()),
                            kind: Some(PresenceKind::File),
                            command: None,
                        },
                    ],
                },
                Check::All {
                    name: None,
                    checks: vec![
                        Check::Presence {
                            name: None,
                            target: Some("a.txt".to_string()),
                            kind: Some(PresenceKind::File),
                            command: None,
                        },
                        Check::Presence {
                            name: None,
                            target: Some("b.txt".to_string()),
                            kind: Some(PresenceKind::File),
                            command: None,
                        },
                    ],
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_all_empty_passes() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::All {
            name: None,
            checks: vec![],
        };

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_any_empty_fails() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let check = Check::Any {
            name: None,
            checks: vec![],
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
    }

    #[test]
    fn evaluator_any_indeterminate_when_all_indeterminate() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("step");

        let check = Check::Any {
            name: None,
            checks: vec![
                Check::Change {
                    name: None,
                    target: "nonexistent1.lock".to_string(),
                    kind: ChangeKind::File,
                    on_change: OnChange::Proceed,
                    require_step: None,
                    baseline: BaselineConfig::EachRun,
                    baseline_snapshot: None,
                    baseline_git: None,
                    size_limit: SizeLimit::default(),
                    scope: SnapshotScope::Project,
                },
                Check::Change {
                    name: None,
                    target: "nonexistent2.lock".to_string(),
                    kind: ChangeKind::File,
                    on_change: OnChange::Proceed,
                    require_step: None,
                    baseline: BaselineConfig::EachRun,
                    baseline_snapshot: None,
                    baseline_git: None,
                    size_limit: SizeLimit::default(),
                    scope: SnapshotScope::Project,
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(
            matches!(result.outcome, CheckOutcome::Indeterminate(_)),
            "all-Indeterminate Any must be Indeterminate, not Failed"
        );
    }

    #[test]
    fn evaluator_any_indeterminate_beats_failed() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("step");

        let check = Check::Any {
            name: None,
            checks: vec![
                Check::Presence {
                    name: None,
                    target: Some("missing.txt".to_string()),
                    kind: Some(PresenceKind::File),
                    command: None,
                },
                Check::Change {
                    name: None,
                    target: "nonexistent.lock".to_string(),
                    kind: ChangeKind::File,
                    on_change: OnChange::Proceed,
                    require_step: None,
                    baseline: BaselineConfig::EachRun,
                    baseline_snapshot: None,
                    baseline_git: None,
                    size_limit: SizeLimit::default(),
                    scope: SnapshotScope::Project,
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(
            matches!(result.outcome, CheckOutcome::Indeterminate(_)),
            "[Failed, Indeterminate] Any must be Indeterminate, not Failed"
        );
    }

    #[test]
    fn evaluator_any_indeterminate_beats_failed_reversed_order() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("step");

        let check = Check::Any {
            name: None,
            checks: vec![
                Check::Change {
                    name: None,
                    target: "nonexistent.lock".to_string(),
                    kind: ChangeKind::File,
                    on_change: OnChange::Proceed,
                    require_step: None,
                    baseline: BaselineConfig::EachRun,
                    baseline_snapshot: None,
                    baseline_git: None,
                    size_limit: SizeLimit::default(),
                    scope: SnapshotScope::Project,
                },
                Check::Presence {
                    name: None,
                    target: Some("missing.txt".to_string()),
                    kind: Some(PresenceKind::File),
                    command: None,
                },
            ],
        };

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
        assert!(
            matches!(result.outcome, CheckOutcome::Indeterminate(_)),
            "[Indeterminate, Failed] Any must be Indeterminate, not Failed"
        );
    }

    #[test]
    fn evaluate_with_parts_keeps_results_up_to_the_one_that_settled_the_group() {
        let project = TempDir::new().unwrap();
        let snapshot_folder = TempDir::new().unwrap();
        fs::write(project.path().join("present.txt"), "").unwrap();
        let context = make_context();
        let mut store = make_store(snapshot_folder.path());
        let mut evaluator = CheckEvaluator::new(project.path(), &context, &mut store);
        let present = "{type: presence, kind: file, target: present.txt}";
        let absent = "{type: presence, kind: file, target: absent.txt}";

        for (kind, outcomes) in [
            ("all", vec![CheckOutcome::Passed, CheckOutcome::Failed]),
            ("any", vec![CheckOutcome::Passed]),
        ] {
            let check: Check = serde_yaml::from_str(&format!(
                "{{type: {kind}, checks: [{present}, {absent}, {present}]}}"
            ))
            .unwrap();

            let evaluated = evaluator.evaluate_with_parts(&check);

            let part_outcomes: Vec<CheckOutcome> = evaluated
                .parts
                .iter()
                .map(|part| part.result.outcome.clone())
                .collect();
            assert_eq!(part_outcomes, outcomes, "{kind}");
            let result = evaluator.evaluate(&check);
            assert_eq!(evaluated.result.outcome, result.outcome, "{kind}");
            assert_eq!(evaluated.result.description, result.description, "{kind}");
        }
    }

    #[test]
    fn evaluate_all_checks_works_for_check_list() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("file.txt"), "content").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let checks = vec![
            Check::Presence {
                name: None,
                target: Some("file.txt".to_string()),
                kind: Some(PresenceKind::File),
                command: None,
            },
            Check::Execution {
                name: None,
                command: "exit 0".to_string(),
                validation: ValidationMode::Success,
            },
        ];

        let result = eval.evaluate_all_checks(&checks);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_change_glob_with_baseline() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("001_create.rb"), "migration 1").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: "*.rb".to_string(),
            kind: ChangeKind::Glob,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let key = SnapshotKey::project("db_migrate", check.config_hash());
        store.record_baseline(
            &key,
            "_last_run",
            "sha256:old_glob_hash".to_string(),
            "*.rb".to_string(),
        );

        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("db_migrate");

        let result = eval.evaluate(&check);
        assert!(!result.passed_check());
    }

    #[test]
    fn evaluator_change_command_with_baseline() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: "echo hello".to_string(),
            kind: ChangeKind::Command,
            on_change: OnChange::Fail,
            require_step: None,
            baseline: BaselineConfig::FirstRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let key = SnapshotKey::project("check_version", check.config_hash());
        store.record_baseline(
            &key,
            "_last_run",
            "sha256:old_output_hash".to_string(),
            "echo hello".to_string(),
        );

        let mut eval =
            CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("check_version");

        let result = eval.evaluate(&check);
        assert!(matches!(result.outcome, CheckOutcome::Indeterminate(_)));
    }

    #[test]
    fn evaluator_change_command_first_run_with_correct_baseline() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let actual_hash = {
            use sha2::{Digest, Sha256};
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg("echo stable")
                .output()
                .unwrap();
            format!("sha256:{}", hex::encode(Sha256::digest(&output.stdout)))
        };

        let check = Check::Change {
            name: None,
            target: "echo stable".to_string(),
            kind: ChangeKind::Command,
            on_change: OnChange::Fail,
            require_step: None,
            baseline: BaselineConfig::FirstRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let key = SnapshotKey::project("check_version", check.config_hash());
        store.record_baseline(&key, "_first_run", actual_hash, "echo stable".to_string());

        let mut eval =
            CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("check_version");

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
        assert!(result.description.contains("unchanged"));
    }

    #[test]
    fn evaluator_with_deserialized_yaml_check() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("node_modules")).unwrap();
        fs::write(temp.path().join("node_modules/.keep"), "").unwrap();

        let yaml = r#"
            type: all
            checks:
              - type: presence
                target: node_modules
                kind: file
              - type: execution
                command: "exit 0"
                validation: success
        "#;

        let check: Check = serde_yaml::from_str(yaml).unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_with_deserialized_any_check() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join(".ruby-version"), "3.2.0").unwrap();

        let yaml = r#"
            type: any
            checks:
              - type: presence
                target: ".ruby-version"
              - type: presence
                target: ".tool-versions"
        "#;

        let check: Check = serde_yaml::from_str(yaml).unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    #[test]
    fn evaluator_change_workflow_scope_uses_workflow_key() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("Gemfile.lock"), "gem contents").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: "Gemfile.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Workflow,
        };

        let current_hash = match compute_target_hash(
            "Gemfile.lock",
            ChangeKind::File,
            temp.path(),
            &SizeLimit::default(),
        ) {
            HashResult::Ok(h) => h,
            _ => panic!("Expected hash"),
        };

        let wf_key = SnapshotKey::workflow("bundle_install", "ci", check.config_hash());
        store.record_baseline(
            &wf_key,
            "_last_run",
            current_hash,
            "Gemfile.lock".to_string(),
        );

        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store)
            .with_step("bundle_install")
            .with_workflow("ci");

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
        assert!(result.description.contains("unchanged"));
    }

    #[test]
    fn evaluator_change_workflow_scope_isolates_from_project() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("Gemfile.lock"), "gem contents").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: "Gemfile.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Workflow,
        };

        let proj_key = SnapshotKey::project("bundle_install", check.config_hash());
        store.record_baseline(
            &proj_key,
            "_last_run",
            "sha256:some_hash".to_string(),
            "Gemfile.lock".to_string(),
        );

        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store)
            .with_step("bundle_install")
            .with_workflow("ci");

        let result = eval.evaluate(&check);
        assert!(matches!(result.outcome, CheckOutcome::Indeterminate(_)));
    }

    #[test]
    fn evaluator_change_workflow_scope_without_workflow_name_falls_back() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("file.txt"), "content").unwrap();

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());

        let check = Check::Change {
            name: None,
            target: "file.txt".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Workflow,
        };

        let current_hash = match compute_target_hash(
            "file.txt",
            ChangeKind::File,
            temp.path(),
            &SizeLimit::default(),
        ) {
            HashResult::Ok(h) => h,
            _ => panic!("Expected hash"),
        };

        let key = SnapshotKey::project("step", check.config_hash());
        store.record_baseline(&key, "_last_run", current_hash, "file.txt".to_string());

        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("step");

        let result = eval.evaluate(&check);
        assert!(result.passed_check());
    }

    fn init_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("failed to execute git");
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test User"]);
        run(&["config", "commit.gpgsign", "false"]);
    }

    fn git_commit_all(dir: &Path, message: &str) {
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("failed to execute git");
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["add", "-A"]);
        run(&["commit", "--no-verify", "-m", message]);
    }

    #[test]
    fn evaluator_change_git_baseline_glob_unchanged_passes() {
        let repo = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        init_git_repo(repo.path());
        fs::create_dir_all(repo.path().join("src/sub")).unwrap();
        fs::write(repo.path().join("src/a.rs"), "pub fn a() {}\n").unwrap();
        fs::write(repo.path().join("src/sub/b.rs"), "pub fn b() {}\n").unwrap();
        fs::write(repo.path().join("README.md"), "# readme\n").unwrap();
        git_commit_all(repo.path(), "initial");

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(repo.path(), &ctx, &mut store).with_step("test");

        let check = Check::Change {
            name: None,
            target: "src/**/*.rs".to_string(),
            kind: ChangeKind::Glob,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: Some("HEAD".to_string()),
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let result = eval.evaluate(&check);
        assert_eq!(
            result.outcome,
            CheckOutcome::Passed,
            "unchanged glob against HEAD must pass, got {:?} ({})",
            result.outcome,
            result.description
        );
    }

    #[test]
    fn evaluator_change_git_baseline_glob_detects_modify_add_delete_and_ignores_unrelated() {
        let repo = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        init_git_repo(repo.path());
        fs::create_dir_all(repo.path().join("src/sub")).unwrap();
        fs::write(repo.path().join("src/a.rs"), "pub fn a() {}\n").unwrap();
        fs::write(repo.path().join("src/sub/b.rs"), "pub fn b() {}\n").unwrap();
        fs::write(repo.path().join("README.md"), "# readme\n").unwrap();
        git_commit_all(repo.path(), "initial");

        let check = Check::Change {
            name: None,
            target: "src/**/*.rs".to_string(),
            kind: ChangeKind::Glob,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: Some("HEAD".to_string()),
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(repo.path(), &ctx, &mut store).with_step("test");

        fs::write(repo.path().join("README.md"), "# edited readme\n").unwrap();
        assert_eq!(eval.evaluate(&check).outcome, CheckOutcome::Passed);

        fs::write(repo.path().join("src/a.rs"), "pub fn a() { 1 }\n").unwrap();
        assert_eq!(eval.evaluate(&check).outcome, CheckOutcome::Failed);

        fs::write(repo.path().join("src/a.rs"), "pub fn a() {}\n").unwrap();
        assert_eq!(eval.evaluate(&check).outcome, CheckOutcome::Passed);

        fs::write(repo.path().join("src/c.rs"), "pub fn c() {}\n").unwrap();
        assert_eq!(eval.evaluate(&check).outcome, CheckOutcome::Failed);
        fs::remove_file(repo.path().join("src/c.rs")).unwrap();

        fs::remove_file(repo.path().join("src/sub/b.rs")).unwrap();
        assert_eq!(eval.evaluate(&check).outcome, CheckOutcome::Failed);
    }

    #[test]
    fn evaluator_change_git_baseline_glob_works_in_monorepo_subdirectory() {
        let repo = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        init_git_repo(repo.path());
        fs::create_dir_all(repo.path().join("crates/app/src")).unwrap();
        fs::write(repo.path().join("root.rs"), "fn root() {}\n").unwrap();
        fs::write(
            repo.path().join("crates/app/src/lib.rs"),
            "pub fn app() {}\n",
        )
        .unwrap();
        git_commit_all(repo.path(), "initial");

        let subdir = repo.path().join("crates/app");
        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(&subdir, &ctx, &mut store).with_step("test");

        let check = Check::Change {
            name: None,
            target: "src/**/*.rs".to_string(),
            kind: ChangeKind::Glob,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: Some("HEAD".to_string()),
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        assert_eq!(eval.evaluate(&check).outcome, CheckOutcome::Passed);

        fs::write(subdir.join("src/lib.rs"), "pub fn app() { 2 }\n").unwrap();
        assert_eq!(eval.evaluate(&check).outcome, CheckOutcome::Failed);
    }

    #[test]
    fn evaluator_change_git_baseline_single_file_and_command() {
        let repo = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        init_git_repo(repo.path());
        fs::write(repo.path().join("Cargo.lock"), "v1\n").unwrap();
        git_commit_all(repo.path(), "initial");

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(repo.path(), &ctx, &mut store).with_step("build");

        let file_check = Check::Change {
            name: None,
            target: "Cargo.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: Some("HEAD".to_string()),
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };
        assert_eq!(eval.evaluate(&file_check).outcome, CheckOutcome::Passed);

        fs::write(repo.path().join("Cargo.lock"), "v2\n").unwrap();
        assert_eq!(eval.evaluate(&file_check).outcome, CheckOutcome::Failed);

        let cmd_check = Check::Change {
            name: None,
            target: "echo hello".to_string(),
            kind: ChangeKind::Command,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: Some("HEAD".to_string()),
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };
        assert!(matches!(
            eval.evaluate(&cmd_check).outcome,
            CheckOutcome::Indeterminate(_)
        ));
    }

    #[test]
    fn evaluator_change_git_baseline_glob_handles_empty_files_dot_prefix_and_invalid_ref() {
        let repo = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        init_git_repo(repo.path());
        fs::create_dir_all(repo.path().join("src")).unwrap();
        fs::write(repo.path().join("src/empty.rs"), "").unwrap();
        fs::write(repo.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        git_commit_all(repo.path(), "Initial commit");

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(repo.path(), &ctx, &mut store).with_step("test");

        let dot_prefix_check = Check::Change {
            name: None,
            target: "./src/**/*.rs".to_string(),
            kind: ChangeKind::Glob,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: Some("HEAD".to_string()),
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };
        assert_eq!(
            eval.evaluate(&dot_prefix_check).outcome,
            CheckOutcome::Passed
        );

        let bad_ref_check = Check::Change {
            name: None,
            target: "src/**/*.rs".to_string(),
            kind: ChangeKind::Glob,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: Some("nonexistent-ref".to_string()),
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };
        assert!(matches!(
            eval.evaluate(&bad_ref_check).outcome,
            CheckOutcome::Indeterminate(_)
        ));
    }

    #[test]
    fn capture_run_baselines_records_starting_hashes_when_targets_change_mid_run() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("src")).unwrap();
        fs::write(temp.path().join("Cargo.lock"), "lock-v1").unwrap();
        fs::write(temp.path().join("src/lib.rs"), "pub fn v1() {}\n").unwrap();
        fs::write(temp.path().join("cmd_state.txt"), "cmd-v1").unwrap();

        let mut ctx = make_context();
        ctx.vars
            .insert("state_file".to_string(), "cmd_state.txt".to_string());

        let file_check = Check::Change {
            name: None,
            target: "Cargo.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };
        let glob_check = Check::Change {
            name: None,
            target: "src/**/*.rs".to_string(),
            kind: ChangeKind::Glob,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::FirstRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Workflow,
        };
        let cmd_check = Check::Change {
            name: None,
            target: "cat ${state_file}".to_string(),
            kind: ChangeKind::Command,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };
        let missing_check = Check::Change {
            name: None,
            target: "created_mid_run.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };
        let named_snapshot_check = Check::Change {
            name: None,
            target: "Cargo.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: Some("v1.0".to_string()),
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };
        let git_baseline_check = Check::Change {
            name: None,
            target: "Cargo.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: Some("HEAD".to_string()),
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let combined = Check::All {
            name: None,
            checks: vec![
                file_check.clone(),
                Check::Any {
                    name: None,
                    checks: vec![glob_check.clone(), cmd_check.clone()],
                },
                missing_check.clone(),
                named_snapshot_check,
                git_baseline_check,
                Check::Presence {
                    name: None,
                    target: Some("Cargo.lock".to_string()),
                    kind: Some(PresenceKind::File),
                    command: None,
                },
            ],
        };

        let mut store = make_store(snap_dir.path());
        let no_step_eval = CheckEvaluator::new(temp.path(), &ctx, &mut store);
        assert!(no_step_eval.capture_run_baselines(&combined).is_empty());

        let captured = {
            let eval = CheckEvaluator::new(temp.path(), &ctx, &mut store)
                .with_step("test")
                .with_workflow("ci");
            eval.capture_run_baselines(&combined)
        };
        assert_eq!(captured.len(), 4);
        assert_eq!(captured.entries()[3].target(), "created_mid_run.lock");
        assert_eq!(captured.entries()[3].hash(), ABSENT_TARGET);
        assert!(!captured.is_empty());
        assert_eq!(captured.entries()[0].baseline_name(), "_last_run");
        assert_eq!(captured.entries()[0].target(), "Cargo.lock");
        assert!(!captured.entries()[0].is_if_absent());
        assert_eq!(
            captured.entries()[0].key(),
            &SnapshotKey::project("test", file_check.config_hash())
        );
        assert_eq!(captured.entries()[1].baseline_name(), "_first_run");
        assert!(captured.entries()[1].is_if_absent());
        assert_eq!(
            captured.entries()[1].key(),
            &SnapshotKey::workflow("test", "ci", glob_check.config_hash())
        );
        assert_eq!(captured.entries()[2].target(), "cat ${state_file}");

        let start_file_hash = captured.entries()[0].hash().to_string();

        fs::write(temp.path().join("Cargo.lock"), "lock-v2").unwrap();
        fs::write(temp.path().join("src/lib.rs"), "pub fn v2() {}\n").unwrap();
        fs::write(temp.path().join("cmd_state.txt"), "cmd-v2").unwrap();
        fs::write(temp.path().join("created_mid_run.lock"), "created").unwrap();

        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store)
            .with_step("test")
            .with_workflow("ci");
        eval.record_captured_baselines(&captured);

        assert_eq!(eval.evaluate(&file_check).outcome, CheckOutcome::Failed);
        assert_eq!(eval.evaluate(&glob_check).outcome, CheckOutcome::Failed);
        assert_eq!(eval.evaluate(&cmd_check).outcome, CheckOutcome::Failed);
        assert!(matches!(
            eval.evaluate(&missing_check).outcome,
            CheckOutcome::Indeterminate(_)
        ));

        fs::write(temp.path().join("Cargo.lock"), "lock-v1").unwrap();
        fs::write(temp.path().join("src/lib.rs"), "pub fn v1() {}\n").unwrap();
        fs::write(temp.path().join("cmd_state.txt"), "cmd-v1").unwrap();

        assert_eq!(eval.evaluate(&file_check).outcome, CheckOutcome::Passed);
        assert_eq!(eval.evaluate(&glob_check).outcome, CheckOutcome::Passed);
        assert_eq!(eval.evaluate(&cmd_check).outcome, CheckOutcome::Passed);

        let stored_file_hash = store
            .get_baseline(
                &SnapshotKey::project("test", file_check.config_hash()),
                "_last_run",
            )
            .unwrap();
        assert_eq!(stored_file_hash, start_file_hash);
    }

    #[test]
    fn capture_run_baselines_unchanged_target_passes_after_recording() {
        let temp = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        fs::write(temp.path().join("Cargo.lock"), "stable").unwrap();

        let check = Check::Change {
            name: None,
            target: "Cargo.lock".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let ctx = make_context();
        let mut store = make_store(snap_dir.path());
        let mut eval = CheckEvaluator::new(temp.path(), &ctx, &mut store).with_step("deps");
        let captured = eval.capture_run_baselines(&check);
        assert_eq!(captured.len(), 1);

        eval.record_captured_baselines(&captured);
        assert_eq!(eval.evaluate(&check).outcome, CheckOutcome::Passed);
    }

    fn evaluate_after(change: impl Fn(&Path), fields: &str) -> EvaluatedCheck {
        let project = TempDir::new().unwrap();
        let snapshots = TempDir::new().unwrap();
        fs::write(project.path().join("deps.lock"), "one").unwrap();
        let context = make_context();
        let check: Check = serde_yaml::from_str(&format!("{{type: change, {fields}}}")).unwrap();
        let mut store = make_store(snapshots.path());
        let mut evaluator =
            CheckEvaluator::new(project.path(), &context, &mut store).with_step("install");
        evaluator.record_run_baselines(&check);
        change(project.path());
        evaluator.evaluate_with_parts(&check)
    }

    fn delete_lock(project: &Path) {
        fs::remove_file(project.join("deps.lock")).unwrap();
    }

    #[test]
    fn watched_file_that_was_deleted_counts_as_a_change() {
        for fields in [
            "target: deps.lock",
            "target: \"*.lock\"",
            "target: \"*.lock\", kind: glob",
            "target: deps.lock, baseline: first_run",
            "target: deps.lock, on_change: fail",
        ] {
            let unchanged = evaluate_after(|_| (), fields);
            assert_eq!(unchanged.result.outcome, CheckOutcome::Passed, "{fields}");

            let deleted = evaluate_after(delete_lock, fields);
            assert_eq!(deleted.result.outcome, CheckOutcome::Failed, "{fields}");
            assert!(!deleted.blocks_history, "{fields}");
        }
    }

    #[test]
    fn deleted_file_with_on_change_require_has_no_verdict() {
        let fields = "target: deps.lock, on_change: require, require_step: setup";
        let deleted = evaluate_after(delete_lock, fields);

        assert!(matches!(
            deleted.result.outcome,
            CheckOutcome::Indeterminate(_)
        ));
        assert_eq!(
            deleted.result.description,
            "\u{25C7} deps.lock changed - setup is the required step"
        );
    }

    #[test]
    fn watched_file_that_grew_over_its_limit_blocks_history() {
        let grown = evaluate_after(
            |project| fs::write(project.join("deps.lock"), "one and more").unwrap(),
            "target: deps.lock, size_limit: 5",
        );

        assert!(matches!(
            grown.result.outcome,
            CheckOutcome::Indeterminate(_)
        ));
        assert!(grown.blocks_history);
    }

    #[test]
    fn watched_command_that_fails_blocks_history() {
        let failed = evaluate_after(delete_lock, "target: cat deps.lock, kind: command");

        assert!(matches!(
            failed.result.outcome,
            CheckOutcome::Indeterminate(_)
        ));
        assert!(failed.blocks_history);
    }

    #[test]
    fn watched_file_replaced_by_a_folder_counts_as_a_change() {
        let replaced = evaluate_after(
            |project| {
                delete_lock(project);
                fs::create_dir(project.join("deps.lock")).unwrap();
            },
            "target: deps.lock",
        );

        assert_eq!(replaced.result.outcome, CheckOutcome::Failed);
        assert!(!replaced.blocks_history);
    }

    #[test]
    fn file_target_with_a_wildcard_works_with_a_git_baseline() {
        let repo = TempDir::new().unwrap();
        let snapshots = TempDir::new().unwrap();
        init_git_repo(repo.path());
        fs::write(repo.path().join("deps.lock"), "one").unwrap();
        git_commit_all(repo.path(), "Add lock");
        let context = make_context();
        let mut store = make_store(snapshots.path());
        let mut evaluator = CheckEvaluator::new(repo.path(), &context, &mut store);
        let check: Check =
            serde_yaml::from_str("{type: change, target: \"*.lock\", baseline_git: HEAD}").unwrap();

        assert_eq!(evaluator.evaluate(&check).outcome, CheckOutcome::Passed);
        fs::write(repo.path().join("deps.lock"), "two").unwrap();
        assert_eq!(evaluator.evaluate(&check).outcome, CheckOutcome::Failed);
        delete_lock(repo.path());
        assert_eq!(evaluator.evaluate(&check).outcome, CheckOutcome::Failed);
    }
}
