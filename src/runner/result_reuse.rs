//! Connects the runners to recorded step results.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::checks::evaluator::{CapturedBaselines, CommandObserver};
use crate::checks::SatisfactionCondition;
use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::config::{BivvyConfig, StateSettings, StepResultKeyConfig};
use crate::error::{BivvyError, Result};
use crate::requirements::checker::GapChecker;
use crate::requirements::probe::EnvironmentProbe;
use crate::snapshots::{RunBaselines, SnapshotStore};
use crate::state::{
    ChangedFiles, DeclaredKeyInputs, Fingerprint, FingerprintOutcome, FingerprintRequest,
    FinishedRun, KeyComputeInputs, LastRun, ProjectScans, RunEnding, RunningStep, StartedRun,
    StateStore, StepOutcome, StepRecord, StepResultStore, ToolPresence, WorktreeInstance,
};
use crate::steps::{ResolvedStep, RunRecorder, StepResult, StepStatus};

use super::decision::{effective_requires_passed, recorded_results_allowed};
use super::execution::default_answer;
use super::required_steps::{RepeatedFlags, RequiredStepsCheck, StartCheck};
use super::run_progress::{InputsOfRun, RunProgress, StepVisit};
use super::satisfaction::{unverified_run_problem, LatestResult};
use super::tool_lookup::{StepTools, ToolLookup, ToolsOnDemand};
use super::workflow::RunContext;

const MAX_NAMED_FILES: usize = 3;

struct ResultsInUse {
    store: StepResultStore,
    unsaved_ends: HashMap<(String, Fingerprint), u64>,
    problems: Vec<String>,
}

impl ResultsInUse {
    fn latest(&self, step: &str, fingerprint: &Fingerprint) -> Option<&StepRecord> {
        let unsaved_start = self
            .unsaved_ends
            .get(&(step.to_string(), fingerprint.clone()));
        self.store
            .latest(step, fingerprint)
            .filter(|record| unsaved_start.is_none_or(|start| record.completion_order > *start))
    }

    fn note_unsaved_end(&mut self, step: &str, run: &LastRun, problem: String) {
        if let Some(fingerprint) = &run.fingerprint {
            self.unsaved_ends
                .insert((step.to_string(), fingerprint.clone()), run.event_order);
        }
        self.problems.push(problem);
    }
}

/// Recorded results used by every step of a run, also while steps run at the same time.
#[derive(Clone)]
pub struct SharedResults(Arc<Mutex<ResultsInUse>>);

impl SharedResults {
    /// Share `store` between the steps of a run.
    pub fn new(store: StepResultStore) -> Self {
        Self(Arc::new(Mutex::new(ResultsInUse {
            store,
            unsaved_ends: HashMap::new(),
            problems: Vec::new(),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, ResultsInUse> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Save changes that are not saved yet, keeping `max_entries` results of each step.
    ///
    /// # Errors
    ///
    /// Returns an error if the results file cannot be read or saved.
    pub fn save(&self, max_entries: usize) -> Result<()> {
        self.lock().store.save(max_entries)
    }

    /// Return what went wrong while saving how steps ended, and forget it.
    pub fn take_problems(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().problems)
    }
}

/// Everything about a run that decides which recorded results belong to it.
pub struct RunScope<'a> {
    /// The `settings.state` section.
    pub state_settings: &'a StateSettings,
    /// The project folder.
    pub project_root: &'a Path,
    /// The workflow, or `None` for `--step` runs.
    pub workflow_name: Option<&'a str>,
    /// The active environment.
    pub active_environment: Option<&'a str>,
    /// Every step in the configuration.
    pub steps: &'a HashMap<String, ResolvedStep>,
    /// The effective workflow overrides of each step.
    pub step_overrides: &'a HashMap<String, StepOverride>,
    /// Base environments of steps from included workflows.
    pub step_base_envs: &'a HashMap<String, HashMap<String, String>>,
    /// Base environment of every other step.
    pub base_env: &'a HashMap<String, String>,
    /// The environment Bivvy itself runs in.
    pub process_env: &'a HashMap<String, String>,
    /// Requirements the environment provides.
    pub provided_requirements: &'a HashSet<String>,
    /// `settings.defaults.reuse_recorded_result`.
    pub reuse_default: Option<bool>,
    /// Whether `--fresh` was given.
    pub fresh: bool,
    /// Whether the workflow sets environment variables of its own.
    pub has_workflow_env: bool,
    /// Flags that a suggested command has to repeat.
    pub repeated_flags: &'a RepeatedFlags,
}

impl<'a> RunScope<'a> {
    /// Describe the run of `workflow_name` that `ctx` starts.
    pub fn for_run(
        config: &'a BivvyConfig,
        steps: &'a HashMap<String, ResolvedStep>,
        ctx: &RunContext<'a>,
        workflow_name: Option<&'a str>,
        step_overrides: &'a HashMap<String, StepOverride>,
        step_base_envs: &'a HashMap<String, HashMap<String, String>>,
    ) -> Self {
        Self {
            state_settings: &config.settings.state,
            project_root: ctx.project_root,
            workflow_name,
            active_environment: ctx.options.active_environment.as_deref(),
            steps,
            step_overrides,
            step_base_envs,
            base_env: ctx.base_env,
            process_env: ctx.process_env,
            provided_requirements: &ctx.options.provided_requirements,
            reuse_default: config.settings.defaults.reuse_recorded_result,
            fresh: ctx.options.fresh,
            has_workflow_env: workflow_name
                .and_then(|name| config.workflows.get(name))
                .is_some_and(|workflow| !workflow.env.is_empty() || workflow.env_file.is_some()),
            repeated_flags: &ctx.options.repeated_flags,
        }
    }
}

/// What is recorded about a step, compared with its inputs now.
pub struct RecordedHistory {
    /// The newest result for the current inputs.
    pub latest: LatestResult,
    /// The step's fingerprint now, when it could be computed.
    pub current: Option<Fingerprint>,
    /// Digest of each input file now, keyed by its path from the project folder.
    pub file_hashes: BTreeMap<String, String>,
    /// The last time the step ran in this folder.
    pub last_run_here: Option<LastRun>,
}

impl RecordedHistory {
    /// Return a history without any result, and say why there is none.
    pub fn none(reason: &str) -> Self {
        Self {
            latest: LatestResult::None {
                reason: reason.to_string(),
            },
            current: None,
            file_hashes: BTreeMap::new(),
            last_run_here: None,
        }
    }
}

/// The steps of the current workflow, and those among them that this run visits.
#[derive(Default)]
struct RunPlan {
    members: HashSet<String>,
    required: HashSet<String>,
}

/// Reads and records the results of the steps in one run.
pub struct ResultSession<'a> {
    results: Option<(SharedResults, WorktreeInstance)>,
    baselines: Option<RunBaselines>,
    scope: RunScope<'a>,
    scans: Arc<ProjectScans>,
    decided: Mutex<Option<DecidedInputs>>,
    requirement_commands_seen: AtomicUsize,
    attempts_seen: AtomicUsize,
    plan: RunPlan,
    progress: Arc<RunProgress>,
    snapshots: Arc<Mutex<SnapshotStore>>,
    activated_path: Mutex<Option<String>>,
}

struct DecidedInputs {
    step: String,
    inputs: FingerprintOutcome,
    period: u64,
}

impl CommandObserver for ResultSession<'_> {
    fn command_ran(&self) {
        self.files_may_have_changed();
    }
}

impl<'a> ResultSession<'a> {
    /// Start using `results` for a run. Without results, nothing is reused or recorded.
    ///
    /// # Errors
    ///
    /// Returns an error if the project folder cannot be read.
    pub fn new(results: Option<SharedResults>, scope: RunScope<'a>) -> Result<Self> {
        let results = results
            .map(|results| {
                WorktreeInstance::identify(scope.project_root).map(|worktree| (results, worktree))
            })
            .transpose()?;
        Ok(Self {
            results,
            baselines: None,
            scans: ProjectScans::new(scope.project_root),
            scope,
            decided: Mutex::new(None),
            requirement_commands_seen: AtomicUsize::new(0),
            attempts_seen: AtomicUsize::new(0),
            plan: RunPlan::default(),
            progress: Arc::default(),
            snapshots: Arc::new(Mutex::new(SnapshotStore::empty())),
            activated_path: Mutex::new(None),
        })
    }

    /// Set where the `each_run` baselines of the steps are saved.
    pub fn with_baselines(mut self, baselines: RunBaselines) -> Self {
        self.baselines = Some(baselines);
        self
    }

    /// Note that something other than a step, such as a command or a user who was
    /// asked something, may have changed files.
    pub fn files_may_have_changed(&self) {
        self.scans.files_may_have_changed();
    }

    /// Let the checks and commands of the rest of the run find the tools in `folders`.
    pub fn use_activated_folders(&self, folders: &[PathBuf]) {
        if folders.is_empty() {
            return;
        }
        let current = self.own_path();
        let entries = folders
            .iter()
            .cloned()
            .chain(std::env::split_paths(&current));
        match joined_path(entries) {
            Some(path) => *self.activated_path() = Some(path),
            None => tracing::warn!("Could not add activated tools to PATH: {folders:?}"),
        }
    }

    fn own_path(&self) -> OsString {
        self.scope
            .process_env
            .get("PATH")
            .map(OsString::from)
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default()
    }

    /// Return the PATH for the checks of `step`, or `None` when it is Bivvy's own. The
    /// checks of a built-in install template also find a tool that was just installed.
    pub fn check_search_path(&self, step: &ResolvedStep) -> Option<String> {
        let search_path = self.search_path();
        if !step.execution.checks_look_in_known_folders {
            return search_path;
        }
        let probe = EnvironmentProbe::run_with_env(|name| {
            let value = self.scope.process_env.get(name).cloned();
            value.ok_or(std::env::VarError::NotPresent)
        });
        let current = search_path.map_or_else(|| self.own_path(), OsString::from);
        let known_folders = probe.augmented_path().iter().cloned();
        joined_path(std::env::split_paths(&current).chain(known_folders))
    }

    fn activated_path(&self) -> MutexGuard<'_, Option<String>> {
        self.activated_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Return the PATH that includes the tools activated in this run, or `None` when
    /// nothing was activated.
    pub fn search_path(&self) -> Option<String> {
        self.activated_path().clone()
    }

    /// Return the environment for a step's hooks and command, with the tools activated
    /// in this run on its PATH.
    pub fn process_env(&self) -> Cow<'a, HashMap<String, String>> {
        let Some(path) = self.search_path() else {
            return Cow::Borrowed(self.scope.process_env);
        };
        let mut process_env = self.scope.process_env.clone();
        process_env.insert("PATH".to_string(), path);
        Cow::Owned(process_env)
    }

    /// Make `checker` look again for tools that were not usable, if a step has ended since
    /// the last call.
    pub(super) fn forget_tools_changed_by_steps(&self, checker: &mut GapChecker<'_>) {
        let attempts = self.progress.attempts_over();
        if self.attempts_seen.swap(attempts, Ordering::Relaxed) != attempts {
            checker.forget_unusable_tools();
        }
    }

    /// Note whether `checker` ran commands since the last call, because they may have
    /// changed files.
    pub(super) fn note_requirement_commands(&self, checker: &GapChecker<'_>) {
        let commands = checker.command_checks_run();
        let seen = self
            .requirement_commands_seen
            .swap(commands, Ordering::Relaxed);
        if seen != commands {
            self.files_may_have_changed();
        }
    }

    pub(super) fn provided_requirements(&self) -> &'a HashSet<String> {
        self.scope.provided_requirements
    }

    /// Return whether results are shared between worktrees.
    pub fn is_tree_mode(&self) -> bool {
        self.scope.state_settings.is_tree_mode()
    }

    /// Return whether recorded results may decide that `step` does not run.
    pub fn allows_reuse(&self, step: &ResolvedStep) -> bool {
        recorded_results_allowed(
            step,
            self.scope.step_overrides,
            self.scope.reuse_default,
            self.scope.fresh,
        )
    }

    /// Compare what is recorded about `step` with its inputs now.
    ///
    /// When nobody can be asked, the defaults of the step's prompts count as answers.
    /// The inputs also count for the start of the step if it is started right after.
    pub fn look_up(
        &self,
        step: &ResolvedStep,
        interpolation: &InterpolationContext,
        interactive: bool,
        tools: &dyn ToolLookup,
    ) -> RecordedHistory {
        let history = self.history(step, interpolation, interactive, tools);
        let current = history.current.clone().zip(self.scans.quiet_period());
        *self.decided() = current.map(|(fingerprint, period)| DecidedInputs {
            step: step.name.clone(),
            inputs: FingerprintOutcome::Known {
                fingerprint,
                file_hashes: history.file_hashes.clone(),
            },
            period,
        });
        history
    }

    fn decided(&self) -> MutexGuard<'_, Option<DecidedInputs>> {
        self.decided.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take_decided_inputs(&self, step: &ResolvedStep) -> Option<FingerprintOutcome> {
        let decided = self.decided().take()?;
        let still_applies =
            decided.step == step.name && self.scans.quiet_period() == Some(decided.period);
        still_applies.then_some(decided.inputs)
    }

    /// Compare what is recorded about `step` with its inputs now, without starting it.
    pub(super) fn history(
        &self,
        step: &ResolvedStep,
        interpolation: &InterpolationContext,
        interactive: bool,
        tools: &dyn ToolLookup,
    ) -> RecordedHistory {
        let Some((results, worktree)) = &self.results else {
            return RecordedHistory::none("recorded results are not available");
        };
        let interpolation = answered(step, interpolation, interactive);
        let outcome = self
            .subject(step, &interpolation, tools.tools_of(step))
            .with_request(|request| self.scans.fingerprint(request));
        let mut results = results.lock();
        results.store.refresh();
        let last_run_here = results.store.last_run(&step.name, worktree).cloned();
        let (latest, current, file_hashes) = match outcome {
            FingerprintOutcome::Unknown { reason } => {
                (LatestResult::None { reason }, None, BTreeMap::new())
            }
            FingerprintOutcome::Known {
                fingerprint,
                file_hashes,
            } => {
                let latest = match results.latest(&step.name, &fingerprint) {
                    Some(record) => latest_result(record),
                    None => LatestResult::None {
                        reason: self.why_no_result(
                            step,
                            last_run_here.as_ref(),
                            &fingerprint,
                            &file_hashes,
                        ),
                    },
                };
                (latest, Some(fingerprint), file_hashes)
            }
        };
        RecordedHistory {
            latest,
            current,
            file_hashes,
            last_run_here,
        }
    }

    fn why_no_result(
        &self,
        step: &ResolvedStep,
        last_run_here: Option<&LastRun>,
        current: &Fingerprint,
        files_now: &BTreeMap<String, String>,
    ) -> String {
        if let Some(problem) = last_run_here.and_then(unverified_run_problem) {
            return problem;
        }
        if last_run_here.is_none_or(|last_run| last_run.fingerprint.as_ref() == Some(current)) {
            return "no recorded result for the current inputs".to_string();
        }
        let changed = "inputs changed since the last run in this folder";
        match self.files_changed_since_run(&step.name, files_now) {
            Some(files) => format!("{changed}: {files}"),
            None => changed.to_string(),
        }
    }

    fn files_changed_since_run(
        &self,
        step: &str,
        files_now: &BTreeMap<String, String>,
    ) -> Option<ChangedFiles> {
        let StepVisit::Passed(inputs) = self.progress.visit(step) else {
            return None;
        };
        let FingerprintOutcome::Known { file_hashes, .. } = &inputs.end else {
            return None;
        };
        ChangedFiles::between(file_hashes, files_now, MAX_NAMED_FILES)
    }

    /// Note that a recorded result was reused, so it is kept longer than unused ones.
    pub fn mark_used(&self, step: &ResolvedStep, fingerprint: &Fingerprint) {
        if let Some((results, _)) = &self.results {
            results.lock().store.touch(&step.name, fingerprint);
        }
    }

    /// Set the baselines that required steps are compared with when an attempt starts.
    pub fn with_snapshots(mut self, snapshots: &SnapshotStore) -> Self {
        self.snapshots = Arc::new(Mutex::new(snapshots.fork()));
        self
    }

    /// Return what records the attempts to run `step`, and refuses to start one while
    /// a step it needs has not passed. The step has to start next.
    pub fn recorder<'r>(
        &'r self,
        step: &ResolvedStep,
        interpolation: &InterpolationContext,
        tools: StepTools,
        start_check: Option<StartCheck>,
    ) -> Option<Arc<dyn RunRecorder + 'r>> {
        let (results, worktree) = self.results.as_ref()?;
        let subject = self.subject(step, interpolation, tools.tools_of(step));
        let decided = match start_check {
            Some(_) => None,
            None => self
                .take_decided_inputs(step)
                .or_else(|| subject.with_request(|request| self.scans.shared_fingerprint(request))),
        };
        Some(Arc::new(StepRunRecorder {
            results: results.clone(),
            worktree: worktree.clone(),
            subject,
            max_entries: self.scope.state_settings.effective_max_entries(),
            attempt: Mutex::new(Attempt {
                decided,
                start_inputs: None,
                running: Some(self.scans.start_step()),
                started: None,
                has_unsaved_baselines: false,
            }),
            baselines: self.baselines.clone(),
            scans: Arc::clone(&self.scans),
            progress: Arc::clone(&self.progress),
            snapshots: Arc::clone(&self.snapshots),
            start_check: start_check.map(|check| (self, check)),
            tools,
        }))
    }

    /// Return what records the attempts to run `step` in a run where nobody can be asked.
    pub(super) fn recorder_without_asking<'r>(
        &'r self,
        step: &ResolvedStep,
        interpolation: &InterpolationContext,
        state: Option<&StateStore>,
        checker: Option<&mut GapChecker<'_>>,
    ) -> Option<Arc<dyn RunRecorder + 'r>> {
        let start_check = self.start_check(step, state, false);
        let tools = self.tools_to_start(step, checker);
        self.recorder(step, interpolation, tools, start_check)
    }

    /// Return what the check at the start of each attempt needs, if `step` needs other
    /// steps to have passed.
    pub(super) fn start_check(
        &self,
        step: &ResolvedStep,
        state: Option<&StateStore>,
        interactive: bool,
    ) -> Option<StartCheck> {
        (!self.required_steps(step).is_empty()).then(|| StartCheck {
            state: state.cloned(),
            interactive,
        })
    }

    /// Set the steps of the current workflow, and those that this run visits.
    pub fn with_plan(mut self, members: &[String], planned: &[String]) -> Self {
        let steps = self.scope.steps;
        self.plan = RunPlan {
            members: members.iter().cloned().collect(),
            required: planned
                .iter()
                .filter_map(|name| steps.get(name))
                .flat_map(|step| self.required_steps(step))
                .collect(),
        };
        self
    }

    /// Return what has happened to each step so far.
    pub fn progress(&self) -> &RunProgress {
        &self.progress
    }

    /// Return the names in the effective `requires_passed` of `step`.
    pub fn required_steps(&self, step: &ResolvedStep) -> Vec<String> {
        effective_requires_passed(step, &step.name, self.scope.step_overrides)
    }

    /// Return whether a step in this run needs `step` to have passed.
    pub fn is_required(&self, step: &str) -> bool {
        self.plan.required.contains(step)
    }

    /// Look for the tools of `step` and of every step that it needs to have passed,
    /// directly or through another step. Finds nothing when no results are recorded.
    pub(super) fn tools_to_start(
        &self,
        step: &ResolvedStep,
        checker: Option<&mut GapChecker<'_>>,
    ) -> StepTools {
        if self.results.is_none() {
            return StepTools::new();
        }
        let on_demand = ToolsOnDemand::new(self, checker);
        let mut tools = StepTools::from([(step.name.clone(), on_demand.tools_of(step))]);
        let mut waiting = self.required_steps(step);
        while let Some(name) = waiting.pop() {
            let Some(required) = self.step(&name).filter(|_| !tools.contains_key(&name)) else {
                continue;
            };
            tools.insert(name, on_demand.tools_of(required));
            waiting.extend(self.required_steps(required));
            waiting.extend(self.owners_of_checks(required));
        }
        tools
    }

    fn owners_of_checks(&self, step: &ResolvedStep) -> Vec<String> {
        step.satisfied_when
            .iter()
            .filter_map(|condition| match condition {
                SatisfactionCondition::Ref { check_ref } => self.owner_of_check(check_ref),
                SatisfactionCondition::Check(_) => None,
            })
            .map(|owner| owner.name.clone())
            .collect()
    }

    pub(super) fn step(&self, name: &str) -> Option<&'a ResolvedStep> {
        self.scope.steps.get(name)
    }

    pub(super) fn owner_of_check(&self, check_ref: &str) -> Option<&'a ResolvedStep> {
        owner_of_check(self.scope.steps, check_ref)
    }

    pub(super) fn project_root(&self) -> &'a Path {
        self.scope.project_root
    }

    pub(super) fn workflow_name(&self) -> Option<&'a str> {
        self.scope.workflow_name
    }

    pub(super) fn step_overrides(&self) -> &'a HashMap<String, StepOverride> {
        self.scope.step_overrides
    }

    pub(super) fn repeated_flags(&self) -> &'a RepeatedFlags {
        self.scope.repeated_flags
    }

    pub(super) fn is_in_workflow(&self, step: &str) -> bool {
        self.scope.workflow_name.is_some() && self.plan.members.contains(step)
    }

    /// Return whether `step` has other results in this workflow than without one.
    pub(super) fn workflow_changes_results(&self, step: &str) -> bool {
        self.scope.workflow_name.is_some()
            && (self.scope.has_workflow_env
                || self.scope.state_settings.key.workflow
                || self.scope.step_overrides.contains_key(step))
    }

    /// Return the environments `step` runs in, when the current one is not among them.
    pub(super) fn other_environments(&self, step: &'a ResolvedStep) -> &'a [String] {
        let allowed = &step.scoping.only_environments;
        match self.scope.active_environment {
            Some(active) if !allowed.iter().any(|name| name == active) => allowed,
            _ => &[],
        }
    }

    fn subject(
        &self,
        step: &ResolvedStep,
        interpolation: &InterpolationContext,
        tools: BTreeMap<String, ToolPresence>,
    ) -> FingerprintSubject {
        let scope = &self.scope;
        let step_override = scope.step_overrides.get(&step.name);
        FingerprintSubject {
            step: step.clone(),
            input_files: step_override
                .and_then(|step_override| step_override.input_files.clone())
                .unwrap_or_else(|| step.execution.input_files.clone()),
            result_key: step_override
                .and_then(|step_override| step_override.result_key.clone())
                .or_else(|| step.execution.result_key.clone()),
            state_settings: scope.state_settings.clone(),
            project_root: scope.project_root.to_path_buf(),
            interpolation: interpolation.clone(),
            step_base_env: scope
                .step_base_envs
                .get(&step.name)
                .unwrap_or(scope.base_env)
                .clone(),
            process_env: self.process_env().into_owned(),
            workflow_name: scope.workflow_name.map(str::to_string),
            active_environment: scope.active_environment.map(str::to_string),
            tools,
        }
    }
}

fn joined_path(entries: impl Iterator<Item = PathBuf>) -> Option<String> {
    std::env::join_paths(entries)
        .ok()
        .and_then(|path| path.into_string().ok())
}

pub(super) fn owner_of_check<'s>(
    steps: &'s HashMap<String, ResolvedStep>,
    check_ref: &str,
) -> Option<&'s ResolvedStep> {
    let (name, step) = steps.iter().find(|(name, _)| {
        check_ref
            .strip_prefix(name.as_str())
            .is_some_and(|rest| rest.starts_with('.'))
    })?;
    (!name.is_empty()).then_some(step)
}

fn latest_result(record: &StepRecord) -> LatestResult {
    match record.result {
        StepOutcome::Pass => LatestResult::Passed(record.clone()),
        StepOutcome::Fail => LatestResult::Failed(record.clone()),
    }
}

fn files_changed_between(
    start: &FingerprintOutcome,
    end: &FingerprintOutcome,
) -> Option<ChangedFiles> {
    match (start, end) {
        (
            FingerprintOutcome::Known {
                file_hashes: before,
                ..
            },
            FingerprintOutcome::Known {
                file_hashes: after, ..
            },
        ) => ChangedFiles::between(before, after, MAX_NAMED_FILES),
        _ => None,
    }
}

fn answered<'c>(
    step: &ResolvedStep,
    interpolation: &'c InterpolationContext,
    interactive: bool,
) -> Cow<'c, InterpolationContext> {
    if interactive || step.output.prompts.is_empty() {
        return Cow::Borrowed(interpolation);
    }
    let mut answered = interpolation.clone();
    for prompt in &step.output.prompts {
        if interpolation.resolve(&prompt.key).is_none() {
            if let Some(answer) = default_answer(prompt) {
                answered.prompts.insert(prompt.key.clone(), answer);
            }
        }
    }
    Cow::Owned(answered)
}

struct FingerprintSubject {
    step: ResolvedStep,
    input_files: Vec<String>,
    result_key: Option<StepResultKeyConfig>,
    state_settings: StateSettings,
    project_root: PathBuf,
    interpolation: InterpolationContext,
    step_base_env: HashMap<String, String>,
    process_env: HashMap<String, String>,
    workflow_name: Option<String>,
    active_environment: Option<String>,
    tools: BTreeMap<String, ToolPresence>,
}

impl FingerprintSubject {
    fn with_request<T>(&self, act: impl FnOnce(&FingerprintRequest<'_>) -> T) -> T {
        let declared_inputs = self.result_key.as_ref().map(|result_key| {
            DeclaredKeyInputs::new(
                result_key,
                &self.step,
                &self.interpolation,
                &self.step_base_env,
                &self.process_env,
            )
        });
        act(&FingerprintRequest {
            key: KeyComputeInputs {
                step: &self.step,
                input_files: &self.input_files,
                declared_inputs: declared_inputs.as_ref(),
                state_settings: &self.state_settings,
                project_root: &self.project_root,
                interpolation: &self.interpolation,
                step_base_env: &self.step_base_env,
                process_env: &self.process_env,
                workflow_name: self.workflow_name.as_deref(),
                active_environment: self.active_environment.as_deref(),
                platform_override: None,
            },
            tools: &self.tools,
        })
    }

    fn known(&self, outcome: &FingerprintOutcome) -> Option<Fingerprint> {
        match outcome {
            FingerprintOutcome::Known { fingerprint, .. } => Some(fingerprint.clone()),
            FingerprintOutcome::Unknown { reason } => {
                tracing::debug!("Step '{}' can't be compared: {reason}", self.step.name);
                None
            }
        }
    }
}

struct StepRunRecorder<'r> {
    results: SharedResults,
    worktree: WorktreeInstance,
    subject: FingerprintSubject,
    max_entries: usize,
    scans: Arc<ProjectScans>,
    baselines: Option<RunBaselines>,
    attempt: Mutex<Attempt>,
    start_check: Option<(&'r ResultSession<'r>, StartCheck)>,
    tools: StepTools,
    progress: Arc<RunProgress>,
    snapshots: Arc<Mutex<SnapshotStore>>,
}

struct Attempt {
    decided: Option<FingerprintOutcome>,
    start_inputs: Option<FingerprintOutcome>,
    running: Option<RunningStep>,
    started: Option<StartedRun>,
    has_unsaved_baselines: bool,
}

impl StepRunRecorder<'_> {
    fn check_required_steps(&self, session: &ResultSession<'_>, check: &StartCheck) -> Result<()> {
        self.scans.files_may_have_changed();
        let mut snapshot_store = self.snapshots().fork();
        let verdict = RequiredStepsCheck {
            session,
            interpolation: &self.subject.interpolation,
            snapshot_store: &mut snapshot_store,
            state: check.state.as_ref(),
            interactive: check.interactive,
            tools: &self.tools,
        }
        .check(&self.subject.step);
        match verdict.refusal() {
            Some(refusal) => Err(BivvyError::RequiredStepsUnmet(refusal)),
            None => Ok(()),
        }
    }

    fn snapshots(&self) -> MutexGuard<'_, SnapshotStore> {
        self.snapshots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn save_to_disk(&self, captured: &mut CapturedBaselines) {
        let Some(baselines) = &self.baselines else {
            return;
        };
        let mut attempt = self.attempt();
        let Some(run_id) = attempt
            .started
            .as_ref()
            .map(|run| run.last_run().run_id.clone())
        else {
            return;
        };
        let step = &self.subject.step.name;
        if let Err(error) = baselines.save(step, captured, || self.is_last_run_here(&run_id)) {
            attempt.has_unsaved_baselines = true;
            captured.discard();
            self.note_problem(error);
        }
    }

    fn set_baselines_aside(&self) -> Result<()> {
        let Some(baselines) = &self.baselines else {
            return Ok(());
        };
        let step = &self.subject.step.name;
        baselines
            .set_aside(step)
            .map_err(|source| BivvyError::BaselinesNotRemoved {
                step: step.clone(),
                source,
            })
    }

    fn is_last_run_here(&self, run_id: &str) -> bool {
        let mut results = self.results.lock();
        results.store.refresh();
        results
            .store
            .last_run(&self.subject.step.name, &self.worktree)
            .is_some_and(|last_run| last_run.run_id == run_id)
    }

    fn note_problem(&self, error: impl std::fmt::Display) {
        let step = &self.subject.step.name;
        self.results.lock().problems.push(format!(
            "Step '{step}': could not save what it watched: {error}"
        ));
    }

    fn attempt(&self) -> MutexGuard<'_, Attempt> {
        self.attempt.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current_inputs(&self) -> FingerprintOutcome {
        self.subject
            .with_request(|request| self.scans.fingerprint(request))
    }

    fn end_inputs(&self, running: RunningStep) -> FingerprintOutcome {
        self.subject.with_request(|request| running.finish(request))
    }

    fn note_ending(&self, ending: RunEnding, start: FingerprintOutcome, end: FingerprintOutcome) {
        let visit = match ending {
            RunEnding::Pass => StepVisit::Passed(Box::new(InputsOfRun { start, end })),
            RunEnding::Fail => StepVisit::Running,
            RunEnding::Cancelled => StepVisit::Cancelled,
        };
        self.progress.note(&self.subject.step.name, visit);
    }
}

impl RunRecorder for StepRunRecorder<'_> {
    fn start(&self) -> Result<()> {
        let mut attempt = self.attempt();
        if let Some((session, check)) = &self.start_check {
            attempt.running = None;
            attempt.decided = None;
            self.check_required_steps(session, check)?;
        }
        let decided = attempt.decided.take();
        let inputs = decided.unwrap_or_else(|| self.current_inputs());
        let fingerprint = self.subject.known(&inputs);
        attempt
            .running
            .get_or_insert_with(|| self.scans.start_step());
        let run = self.results.lock().store.begin_run(
            &self.subject.step.name,
            &self.worktree,
            fingerprint.as_ref(),
        )?;
        attempt.started = Some(run);
        attempt.start_inputs = Some(inputs);
        attempt.has_unsaved_baselines = false;
        self.progress
            .note(&self.subject.step.name, StepVisit::Running);
        self.set_baselines_aside()
    }

    fn save_baselines(&self, captured: &mut CapturedBaselines) {
        self.save_to_disk(captured);
        captured.record_into(&mut self.snapshots());
    }

    fn finish(&self, result: &Result<StepResult>) {
        let (running, started, start_inputs, has_unsaved_baselines) = {
            let mut attempt = self.attempt();
            (
                attempt.running.take(),
                attempt.started.take(),
                attempt.start_inputs.take(),
                attempt.has_unsaved_baselines,
            )
        };
        let (Some(running), Some(run), Some(start_inputs)) = (running, started, start_inputs)
        else {
            return;
        };
        let ending = run_ending(result);
        let result = result.as_ref().ok();
        let end_inputs = if ending == RunEnding::Cancelled {
            unread_inputs("the step was cancelled")
        } else if has_unsaved_baselines {
            unread_inputs("what it watched could not be saved")
        } else {
            self.end_inputs(running)
        };
        let finished = FinishedRun {
            ending,
            duration: result.map(|result| result.duration).unwrap_or_default(),
            exit_code: result.and_then(|result| result.exit_code),
            fingerprint_after: self.subject.known(&end_inputs),
            changed_files: files_changed_between(&start_inputs, &end_inputs),
        };
        self.note_ending(ending, start_inputs, end_inputs);
        let step = &self.subject.step.name;
        let mut results = self.results.lock();
        if let Err(error) = results.store.finish_run(&run, &finished, self.max_entries) {
            results.note_unsaved_end(step, run.last_run(), format!("Step '{step}': {error}"));
        }
    }
}

fn unread_inputs(reason: &str) -> FingerprintOutcome {
    FingerprintOutcome::Unknown {
        reason: reason.to_string(),
    }
}

fn run_ending(result: &Result<StepResult>) -> RunEnding {
    match result.as_ref().map(StepResult::status) {
        Ok(StepStatus::Completed) => RunEnding::Pass,
        Ok(StepStatus::Cancelled) => RunEnding::Cancelled,
        _ => RunEnding::Fail,
    }
}

#[cfg(test)]
mod tests;
