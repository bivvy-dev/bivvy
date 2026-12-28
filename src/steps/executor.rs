//! Step execution engine.
//!
//! Executes resolved steps with proper environment handling,
//! interpolation, and hook execution.

use crate::checks::check_folder::CheckFolder;
use crate::checks::evaluator::{capture_run_baselines, CapturedBaselines};
use crate::checks::CheckResult;
use crate::config::interpolation::{resolve_string, InterpolationContext};
use crate::config::SlotWeight;
use crate::error::{BivvyError, Result};
use crate::runner::json_report::{build_step_secret_masker, SENSITIVE_COMMAND_PLACEHOLDER};
use crate::runner::run_lock::process::{
    begin_cancelled_teardown, is_signal_cancelled, set_active_child_pgid,
};
use crate::runner::run_lock::{CancelSignalGuard, RunLockGuard};
use crate::runner::run_slots::{
    acquire_for_step, RunSlotsPolicy, SlotAcquireOutcome, SlotRequest, WaitStatusCallback,
};
use crate::secrets::{OutputMasker, SecretMatcher};
use crate::shell::{
    execute, execute_streaming, CommandOptions, OutputCallback, OutputLine, OutputSink, SpawnHook,
    TerminationReason,
};
use crate::steps::resolved::ResolvedStep;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Environment variable set on `after` hooks with the step's outcome
/// (`"passed"`, `"failed"`, or `"cancelled"`).
pub const STEP_OUTCOME_ENV: &str = "BIVVY_STEP_OUTCOME";

/// Environment variable set on `after` hooks with the step's name.
pub const STEP_NAME_ENV: &str = "BIVVY_STEP_NAME";

/// Environment variable set on `after` hooks with the step command's exit code
/// when available.
pub const STEP_EXIT_CODE_ENV: &str = "BIVVY_STEP_EXIT_CODE";

/// Outcome exposed to a step's `after` hooks via [`STEP_OUTCOME_ENV`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepHookOutcome {
    /// All `before` hooks and the step command succeeded.
    Passed,
    /// A `before` hook or the step command failed.
    Failed,
    /// The step was cancelled or interrupted while running.
    Cancelled,
}

impl StepHookOutcome {
    /// Stable string representation exported in [`STEP_OUTCOME_ENV`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Status of a step in the workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    /// Step is waiting to run.
    Pending,

    /// Step is currently executing.
    Running,

    /// Step completed successfully.
    Completed,

    /// Step failed.
    Failed,

    /// Step was skipped (already complete or dependency failed).
    Skipped,

    /// Step was cancelled while running.
    Cancelled,
}

impl StepStatus {
    /// Check if this is a terminal state (no more changes expected).
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            StepStatus::Completed
                | StepStatus::Failed
                | StepStatus::Skipped
                | StepStatus::Cancelled
        )
    }

    /// Get a display character for this status.
    pub fn display_char(&self) -> char {
        match self {
            StepStatus::Pending => '○',
            StepStatus::Running => '◉',
            StepStatus::Completed => '✓',
            StepStatus::Failed => '✗',
            StepStatus::Skipped => '⊘',
            StepStatus::Cancelled => '⊗',
        }
    }

    /// Title-case label shown in the run-path step result line.
    ///
    /// This is the single source of truth for what appears next to
    /// `display_char()` on the post-spinner result row, e.g. the
    /// `Completed` in `      ✓ Completed (43ms)`.
    pub fn label(&self) -> &'static str {
        match self {
            StepStatus::Pending => "Pending",
            StepStatus::Running => "Running",
            StepStatus::Completed => "Completed",
            StepStatus::Failed => "Failed",
            StepStatus::Skipped => "Skipped",
            StepStatus::Cancelled => "Cancelled",
        }
    }
}

impl std::fmt::Display for StepStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            StepStatus::Pending => "pending",
            StepStatus::Running => "running",
            StepStatus::Completed => "completed",
            StepStatus::Failed => "failed",
            StepStatus::Skipped => "skipped",
            StepStatus::Cancelled => "cancelled",
        };
        write!(f, "{}", s)
    }
}

/// Keeps track of a step's attempts to run, such as in a file other processes read.
pub trait RunRecorder: Send + Sync {
    /// Save that the step starts. Called after the step holds its run lock and run
    /// slot, and before its first `before` hook.
    ///
    /// # Errors
    ///
    /// Returns an error if the step may not start, or if the start could not be saved.
    /// The step does not run then.
    fn start(&self) -> Result<()>;

    /// Save what a successful attempt watched, before [`finish`](Self::finish) is called.
    ///
    /// A recorder that saves baselines itself leaves only the saved ones in
    /// `baselines`. The default leaves all of them to the caller.
    fn save_baselines(&self, _baselines: &mut CapturedBaselines) {}

    /// Save how the attempt that started last ended.
    fn finish(&self, result: &Result<StepResult>);
}

/// Why a step did not have to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SatisfiedBy {
    /// Its `check` or `checks` passed.
    Check,
    /// Its `satisfied_when` conditions passed.
    SatisfiedWhen,
    /// It passed before with the same inputs.
    RecordedPass,
}

/// Result of executing a step.
#[derive(Debug)]
pub struct StepResult {
    /// Step name.
    pub name: String,

    /// Whether the step succeeded.
    pub success: bool,

    /// Execution duration.
    pub duration: Duration,

    /// Exit code (if command was run).
    pub exit_code: Option<i32>,

    /// Whether step was skipped (already complete).
    pub skipped: bool,

    /// Whether step was cancelled before completing.
    pub cancelled: bool,

    /// Lock ID associated with a cancelled locked step, acknowledged after
    /// state and event logs are flushed.
    pub cancel_lock_id: Option<String>,

    pub(crate) cancel_signal_guard: Option<CancelSignalGuard>,

    /// Completion check result (if run).
    pub check_result: Option<CheckResult>,

    /// Error message (if failed).
    pub error: Option<String>,

    /// Captured output with secret values masked (if available).
    pub output: Option<String>,

    /// Captured standard output stream (secret-masked, `None` for sensitive steps or non-executed steps).
    pub stdout: Option<String>,

    /// Captured standard error stream (secret-masked, `None` for sensitive steps or non-executed steps).
    pub stderr: Option<String>,

    /// UTC timestamp when the step started executing, if executed.
    pub started_at: Option<DateTime<Utc>>,

    /// Number of execution attempts (`0` if not executed, `1+` if executed).
    pub attempts: u32,

    /// Resolved command string (redacted if `sensitive`, secret-masked otherwise).
    pub resolved_command: Option<String>,

    /// Recovery detail (e.g., "succeeded on retry (attempt 2)", "skipped by user").
    pub recovery_detail: Option<String>,

    /// Reason the step was stopped early by timeout or no-output watchdog, if any.
    pub termination_reason: Option<TerminationReason>,

    /// Errors reported by `after` hooks when `after_always` is enabled.
    ///
    /// Recorded without changing the step's own outcome or hiding its error.
    pub after_hook_errors: Vec<String>,

    /// Automatic change-check baselines captured before the step command started.
    pub captured_baselines: Option<CapturedBaselines>,

    /// Why the step ran, if it did.
    pub run_reason: Option<String>,

    /// Why the step did not have to run, if it was satisfied.
    pub satisfied_by: Option<SatisfiedBy>,

    pub(crate) unmasked_output: Option<UnmaskedOutput>,
}

/// Output of a failed step as it was printed, for finding a fix. It can hold secret
/// values, so it is never shown, logged or saved.
pub(crate) struct UnmaskedOutput(pub(crate) String);

impl std::fmt::Debug for UnmaskedOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UnmaskedOutput")
    }
}

struct MaskedSink {
    sink: OutputCallback,
    masker: OutputMasker,
}

impl OutputSink for MaskedSink {
    fn write_line(&self, line: OutputLine) {
        self.sink.write_line(match line {
            OutputLine::Stdout(text) => OutputLine::Stdout(self.masker.mask(&text)),
            OutputLine::Stderr(text) => OutputLine::Stderr(self.masker.mask(&text)),
        });
    }
}

impl StepResult {
    /// Create a skipped result (user actively declined to run this step).
    pub fn skipped(name: &str, check_result: CheckResult) -> Self {
        Self {
            name: name.to_string(),
            success: true,
            duration: Duration::ZERO,
            exit_code: None,
            skipped: true,
            cancelled: false,
            cancel_lock_id: None,
            cancel_signal_guard: None,
            check_result: Some(check_result),
            error: None,
            output: None,
            stdout: None,
            stderr: None,
            started_at: None,
            attempts: 0,
            resolved_command: None,
            recovery_detail: None,
            termination_reason: None,
            after_hook_errors: Vec::new(),
            captured_baselines: None,
            run_reason: None,
            satisfied_by: None,
            unmasked_output: None,
        }
    }

    /// Create a check-passed result (check passed, step didn't need to run).
    ///
    /// Unlike `skipped`, this records as a successful completion - dependents
    /// should proceed, and the summary shows ✓ instead of ○.
    pub fn check_passed(name: &str, check_result: CheckResult) -> Self {
        Self {
            name: name.to_string(),
            success: true,
            duration: Duration::ZERO,
            exit_code: None,
            skipped: false,
            cancelled: false,
            cancel_lock_id: None,
            cancel_signal_guard: None,
            check_result: Some(check_result),
            error: None,
            output: None,
            stdout: None,
            stderr: None,
            started_at: None,
            attempts: 0,
            resolved_command: None,
            recovery_detail: None,
            termination_reason: None,
            after_hook_errors: Vec::new(),
            captured_baselines: None,
            run_reason: None,
            satisfied_by: None,
            unmasked_output: None,
        }
    }

    /// Create a success result.
    pub fn success(
        name: &str,
        duration: Duration,
        exit_code: Option<i32>,
        output: Option<String>,
    ) -> Self {
        Self {
            name: name.to_string(),
            success: true,
            duration,
            exit_code,
            skipped: false,
            cancelled: false,
            cancel_lock_id: None,
            cancel_signal_guard: None,
            check_result: None,
            error: None,
            output,
            stdout: None,
            stderr: None,
            started_at: None,
            attempts: 1,
            resolved_command: None,
            recovery_detail: None,
            termination_reason: None,
            after_hook_errors: Vec::new(),
            captured_baselines: None,
            run_reason: None,
            satisfied_by: None,
            unmasked_output: None,
        }
    }

    /// Create a failure result.
    pub fn failure(name: &str, duration: Duration, error: String, output: Option<String>) -> Self {
        Self {
            name: name.to_string(),
            success: false,
            duration,
            exit_code: None,
            skipped: false,
            cancelled: false,
            cancel_lock_id: None,
            cancel_signal_guard: None,
            check_result: None,
            error: Some(error),
            output,
            stdout: None,
            stderr: None,
            started_at: None,
            attempts: 1,
            resolved_command: None,
            recovery_detail: None,
            termination_reason: None,
            after_hook_errors: Vec::new(),
            captured_baselines: None,
            run_reason: None,
            satisfied_by: None,
            unmasked_output: None,
        }
    }

    /// Create the result of a step that was not allowed to start, because of `reason`.
    pub fn blocked(name: &str, reason: String) -> Self {
        Self::failure(name, Duration::ZERO, reason, None).with_attempts(0)
    }

    /// Create a cancelled result.
    pub fn cancelled(
        name: &str,
        duration: Duration,
        detail: Option<String>,
        cancel_lock_id: Option<String>,
    ) -> Self {
        Self {
            name: name.to_string(),
            success: false,
            duration,
            exit_code: None,
            skipped: false,
            cancelled: true,
            cancel_lock_id,
            cancel_signal_guard: None,
            check_result: None,
            error: None,
            output: None,
            stdout: None,
            stderr: None,
            started_at: None,
            attempts: 1,
            resolved_command: None,
            recovery_detail: detail,
            termination_reason: None,
            after_hook_errors: Vec::new(),
            captured_baselines: None,
            run_reason: None,
            satisfied_by: None,
            unmasked_output: None,
        }
    }

    /// Attach captured stdout and stderr streams to this step result.
    pub fn with_streams(mut self, stdout: Option<String>, stderr: Option<String>) -> Self {
        self.stdout = stdout;
        self.stderr = stderr;
        self
    }

    /// Attach the UTC start timestamp to this step result.
    pub fn with_started_at(mut self, started_at: DateTime<Utc>) -> Self {
        self.started_at = Some(started_at);
        self
    }

    /// Attach the number of execution attempts to this step result.
    pub fn with_attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts;
        self
    }

    /// Attach the resolved (and masked/redacted) command string to this step result.
    pub fn with_resolved_command(mut self, command: String) -> Self {
        self.resolved_command = Some(command);
        self
    }

    /// Attach a timeout or no-output termination reason to this step result.
    pub fn with_termination_reason(mut self, reason: TerminationReason) -> Self {
        self.termination_reason = Some(reason);
        self
    }

    pub(crate) fn with_cancel_signal_guard(mut self, guard: Option<CancelSignalGuard>) -> Self {
        self.cancel_signal_guard = guard;
        self
    }

    /// Attach the command exit code to this step result.
    pub fn with_exit_code(mut self, exit_code: Option<i32>) -> Self {
        self.exit_code = exit_code;
        self
    }

    /// Attach `after` hook failures without altering the step's own result or error.
    pub fn with_after_hook_errors(mut self, errors: Vec<String>) -> Self {
        self.after_hook_errors = errors;
        self
    }

    /// Attach pre-run change-check baselines captured before the step command started.
    pub fn with_captured_baselines(mut self, captured: Option<CapturedBaselines>) -> Self {
        self.captured_baselines = captured;
        self
    }

    /// Set why the step did not have to run.
    pub fn with_satisfied_by(mut self, satisfied_by: SatisfiedBy) -> Self {
        self.satisfied_by = Some(satisfied_by);
        self
    }

    /// Whether a recorded pass is why the step was skipped, not its own conditions.
    pub fn satisfied_from_history(&self) -> bool {
        self.satisfied_by == Some(SatisfiedBy::RecordedPass)
    }

    /// Get the status of this result.
    pub fn status(&self) -> StepStatus {
        if self.cancelled {
            StepStatus::Cancelled
        } else if self.skipped {
            StepStatus::Skipped
        } else if self.success {
            StepStatus::Completed
        } else {
            StepStatus::Failed
        }
    }

    /// Whether the step was not allowed to start.
    pub fn was_blocked(&self) -> bool {
        self.status() == StepStatus::Failed && self.attempts == 0
    }

    /// Whether this result represents a step whose check passed without
    /// actually executing the command (the work was already done).
    pub fn was_check_passed(&self) -> bool {
        self.success && !self.skipped && self.check_result.is_some() && self.duration.is_zero()
    }

    /// Whether the step's command actually executed (succeeded or failed),
    /// as opposed to being skipped or short-circuited by a passing check.
    pub fn actually_executed(&self) -> bool {
        !self.skipped && !self.was_check_passed()
    }

    /// Generate a summary line for display.
    pub fn summary_line(&self) -> String {
        let status = self.status();
        let duration_str = format_duration(self.duration);

        match status {
            StepStatus::Completed => {
                format!("{} {} ({})", status.display_char(), self.name, duration_str)
            }
            StepStatus::Skipped => {
                let reason = self
                    .check_result
                    .as_ref()
                    .map(|c| c.description.as_str())
                    .unwrap_or("already complete");
                format!("{} {} ({})", status.display_char(), self.name, reason)
            }
            StepStatus::Failed => {
                let error = self.error.as_deref().unwrap_or("unknown error");
                format!("{} {} - {}", status.display_char(), self.name, error)
            }
            StepStatus::Cancelled => {
                format!("{} {} (cancelled)", status.display_char(), self.name)
            }
            _ => format!("{} {}", status.display_char(), self.name),
        }
    }
}

fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    let millis = duration.subsec_millis();

    if secs == 0 {
        format!("{}ms", millis)
    } else if secs < 60 {
        format!("{}.{}s", secs, millis / 100)
    } else {
        let mins = secs / 60;
        let secs = secs % 60;
        format!("{}m {}s", mins, secs)
    }
}

/// Options for step execution.
#[derive(Clone, Default)]
pub struct ExecutionOptions<'a> {
    /// Force run even if completed.
    pub force: bool,

    /// Dry run mode (don't actually execute).
    pub dry_run: bool,

    /// Capture output instead of streaming.
    pub capture_output: bool,

    /// Additional secret patterns to mask.
    pub secret_patterns: Vec<String>,

    /// Workflow name recorded in the worktree run lock when enabled.
    pub run_lock_workflow: Option<String>,

    /// Session JSONL log path recorded in the worktree run lock when enabled.
    pub run_lock_log_path: Option<PathBuf>,

    /// Optional workflow-level override for the step's `run_lock` flag.
    pub run_lock_override: Option<bool>,

    /// Optional workflow-level override for the step's wall-clock timeout.
    /// `None` inherits the step's timeout; `Some(None)` disables it; `Some(Some(d))` sets it.
    pub timeout_override: Option<Option<Duration>>,

    /// Optional workflow-level override for the step's no-output watchdog limit.
    /// `None` inherits the step's watchdog; `Some(None)` disables it; `Some(Some(d))` sets it.
    pub no_output_timeout_override: Option<Option<Duration>>,

    /// Effective `after_always` setting resolved across workflow, step, and
    /// global defaults. When `None`, falls back to the step's own setting
    /// (`false` if unset).
    pub after_always: Option<bool>,

    /// Optional machine-wide run-slot budget and pre-run resource policy.
    pub run_slots: Option<RunSlotsPolicy>,

    /// Optional workflow-level override for the step's run-slot weight.
    pub slot_weight_override: Option<SlotWeight>,

    /// Optional callback notified while waiting for run slots or delayed checks.
    pub wait_callback: Option<WaitStatusCallback>,

    /// Records when the step starts and how it ends. Not used in a dry run.
    pub recorder: Option<Arc<dyn RunRecorder + 'a>>,

    /// The PATH the step's checks use, or `None` when they use Bivvy's own.
    pub check_search_path: Option<String>,
}

impl std::fmt::Debug for ExecutionOptions<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutionOptions")
            .field("force", &self.force)
            .field("dry_run", &self.dry_run)
            .field("capture_output", &self.capture_output)
            .field("secret_patterns", &self.secret_patterns)
            .field("run_lock_workflow", &self.run_lock_workflow)
            .field("run_lock_log_path", &self.run_lock_log_path)
            .field("run_lock_override", &self.run_lock_override)
            .field("timeout_override", &self.timeout_override)
            .field(
                "no_output_timeout_override",
                &self.no_output_timeout_override,
            )
            .field("after_always", &self.after_always)
            .field("run_slots", &self.run_slots)
            .field("slot_weight_override", &self.slot_weight_override)
            .field("wait_callback", &self.wait_callback.is_some())
            .field("recorder", &self.recorder.is_some())
            .field("check_search_path", &self.check_search_path)
            .finish()
    }
}

/// Build the merged environment a step will run with.
///
/// Layers are applied lowest → highest:
///
/// 1. `base_env` — pre-merged YAML layers (settings.env_vars + workflow.env)
/// 2. step `env_file` — loaded from disk if `step.env_vars.env_file` is set
/// 3. step `env` — inline `env:` map on the step
/// 4. `process_env` — the parent process environment
///
/// The parent process env wins last so that shell-exported variables
/// (`DATABASE_URL=... bivvy run`) override values declared in YAML.
///
/// # Errors
///
/// Returns an error if `step.env_vars.env_file` is set, the file is missing,
/// and `env_file_optional` is false.
pub fn build_step_env(
    step: &ResolvedStep,
    project_root: &Path,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
) -> Result<HashMap<String, String>> {
    merge_step_env(step, project_root, base_env, process_env, true)
}

pub(crate) fn build_step_env_lenient(
    step: &ResolvedStep,
    project_root: &Path,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
) -> HashMap<String, String> {
    merge_step_env(step, project_root, base_env, process_env, false).unwrap_or_default()
}

fn merge_step_env(
    step: &ResolvedStep,
    project_root: &Path,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    require_env_file: bool,
) -> Result<HashMap<String, String>> {
    let mut env = base_env.clone();

    if let Some(ref env_file_path) = step.env_vars.env_file {
        let resolved_path = project_root.join(env_file_path);
        if require_env_file && !step.env_vars.env_file_optional {
            let file_env = crate::config::load_env_file(&resolved_path)?;
            env.extend(file_env);
        } else {
            let file_env = crate::config::load_env_file_optional(&resolved_path);
            env.extend(file_env);
        }
    }

    env.extend(
        step.env_vars
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );

    env.extend(process_env.iter().map(|(k, v)| (k.clone(), v.clone())));

    Ok(env)
}

/// Execute a single step.
///
/// See [`build_step_env`] for the env-layering precedence.
pub fn execute_step(
    step: &ResolvedStep,
    project_root: &Path,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    options: &ExecutionOptions<'_>,
    output_callback: Option<OutputCallback>,
) -> Result<StepResult> {
    let check_context = &context.with_step_inputs(&step.inputs);
    let context = check_context;

    let env = build_step_env(step, project_root, base_env, process_env)?;

    let mut ctx_with_env = context.clone();
    ctx_with_env.env = env.clone();
    let context = &ctx_with_env;

    let json_masker = build_step_secret_masker(&env, context, &options.secret_patterns);
    let output_callback = output_callback.map(|sink| {
        let masker = build_step_secret_masker(&env, context, &options.secret_patterns);
        Box::new(MaskedSink { sink, masker }) as OutputCallback
    });

    if options.dry_run {
        let (display, resolved_cmd) = if step.behavior.sensitive {
            (
                "Would run: [SENSITIVE]".to_string(),
                SENSITIVE_COMMAND_PLACEHOLDER.to_string(),
            )
        } else {
            let command = resolve_string(&step.execution.command, context)?;
            let masked = json_masker.mask(&command);
            (format!("Would run: {}", masked), masked)
        };
        return Ok(
            StepResult::success(&step.name, Duration::ZERO, None, Some(display))
                .with_attempts(0)
                .with_resolved_command(resolved_cmd),
        );
    }

    let command = resolve_string(&step.execution.command, context)?;
    let safe_command = if step.behavior.sensitive {
        SENSITIVE_COMMAND_PLACEHOLDER.to_string()
    } else {
        json_masker.mask(&command)
    };

    if command.trim().is_empty() {
        return Err(BivvyError::StepExecutionError {
            step: step.name.clone(),
            message: "step has no command to execute (command is empty)".to_string(),
        });
    }

    let effective_timeout = options.timeout_override.unwrap_or(step.execution.timeout);
    let effective_no_output_timeout = options
        .no_output_timeout_override
        .unwrap_or(step.execution.no_output_timeout);
    let after_always = options
        .after_always
        .or(step.hooks.after_always)
        .unwrap_or(false);
    let mut cancel_state = StepCancellationState::setup(
        step,
        project_root,
        options,
        after_always,
        effective_timeout.is_some() || effective_no_output_timeout.is_some(),
    )?;

    let _slot_guard = if let Some(ref policy) = options.run_slots {
        let _wait_signal_guard = (cancel_state.lock_guard.is_none()
            && cancel_state.interrupt_guard.is_none())
        .then(CancelSignalGuard::install);
        let request = SlotRequest {
            step: step.name.clone(),
            workflow: options
                .run_lock_workflow
                .clone()
                .unwrap_or_else(|| "default".to_string()),
            worktree: project_root.to_path_buf(),
            weight: options.slot_weight_override.or(step.behavior.slot_weight),
        };
        match acquire_for_step(
            policy,
            &request,
            &|| cancel_state.is_cancelled() || is_signal_cancelled(),
            options.wait_callback.as_ref(),
        )? {
            SlotAcquireOutcome::Acquired(guard) => guard,
            SlotAcquireOutcome::Cancelled => {
                let (cancel_lock_id, signal_guard) = cancel_state.release_for_cancelled_teardown();
                return Ok(StepResult::cancelled(
                    &step.name,
                    Duration::ZERO,
                    Some("Cancelled while waiting for run slot".to_string()),
                    cancel_lock_id,
                )
                .with_cancel_signal_guard(signal_guard)
                .with_resolved_command(safe_command));
            }
        }
    } else {
        None
    };

    if let Some(recorder) = &options.recorder {
        recorder.start()?;
    }
    let mut captured_baselines = step.execution.effective_check().map(|check| {
        capture_run_baselines(
            &check,
            CheckFolder {
                project_root,
                search_path: options.check_search_path.as_deref(),
            },
            check_context,
            &step.name,
            options.run_lock_workflow.as_deref(),
        )
    });

    let started_at = Utc::now();
    let step_start = Instant::now();
    let hook_ctx = HookExecutionContext {
        step,
        project_root,
        context,
        env: &env,
        options,
        effective_timeout,
        effective_no_output_timeout,
    };

    let result = execute_step_body(
        step,
        project_root,
        &env,
        &command,
        &safe_command,
        &json_masker,
        options,
        output_callback,
        &hook_ctx,
        &mut cancel_state,
        after_always,
        started_at,
        step_start,
        effective_timeout,
        effective_no_output_timeout,
    );
    if let Some(recorder) = &options.recorder {
        if let (true, Some(baselines)) = (is_completed(&result), &mut captured_baselines) {
            recorder.save_baselines(baselines);
        }
        recorder.finish(&result);
    }

    let mut result = result?;
    if let Some(output) = result.output.take() {
        result.output = Some(json_masker.mask(&output));
        result.unmasked_output = (!result.success).then_some(UnmaskedOutput(output));
    }
    Ok(result.with_captured_baselines(captured_baselines))
}

fn is_completed(result: &Result<StepResult>) -> bool {
    matches!(result, Ok(result) if result.status() == StepStatus::Completed)
}

#[allow(clippy::too_many_arguments)]
fn execute_step_body(
    step: &ResolvedStep,
    project_root: &Path,
    env: &HashMap<String, String>,
    command: &str,
    safe_command: &str,
    json_masker: &OutputMasker,
    options: &ExecutionOptions<'_>,
    output_callback: Option<OutputCallback>,
    hook_ctx: &HookExecutionContext<'_>,
    cancel_state: &mut StepCancellationState,
    after_always: bool,
    started_at: DateTime<Utc>,
    step_start: Instant,
    effective_timeout: Option<Duration>,
    effective_no_output_timeout: Option<Duration>,
) -> Result<StepResult> {
    if let Some(early_result) = run_before_hooks(hook_ctx, cancel_state, after_always, step_start)?
    {
        return Ok(early_result
            .with_started_at(started_at)
            .with_resolved_command(safe_command.to_string()));
    }

    if cancel_state.is_cancelled() {
        return Ok(
            finish_cancelled(hook_ctx, cancel_state, after_always, step_start)
                .with_started_at(started_at)
                .with_resolved_command(safe_command.to_string()),
        );
    }

    let command_timeout = if step.hooks.before.is_empty() {
        effective_timeout
    } else {
        let Some(remaining) = remaining_step_timeout(effective_timeout, step_start) else {
            let reason = TerminationReason::Timeout(effective_timeout.unwrap_or(Duration::ZERO));
            let timeout_result = StepResult::failure(
                &step.name,
                step_start.elapsed(),
                format!("Command {}", reason.description()),
                None,
            )
            .with_termination_reason(reason)
            .with_started_at(started_at)
            .with_resolved_command(safe_command.to_string());
            return Ok(finish_failure(
                hook_ctx,
                cancel_state,
                after_always,
                step_start,
                timeout_result,
            ));
        };
        remaining
    };

    let cmd_options = CommandOptions {
        cwd: Some(project_root.to_path_buf()),
        env: env.clone(),
        capture_stdout: options.capture_output || output_callback.is_none(),
        capture_stderr: options.capture_output || output_callback.is_none(),
        stdin_null: true,
        timeout: command_timeout,
        no_output_timeout: effective_no_output_timeout,
        isolate_process_group: cancel_state.isolate_children,
        on_spawn: cancel_state.spawn_hook.clone(),
    };

    let cmd_result = if let Some(callback) = output_callback {
        execute_streaming(command, &cmd_options, callback)
    } else {
        execute(command, &cmd_options)
    };
    cancel_state.clear_active_child();

    if cancel_state.is_cancelled() {
        return Ok(
            finish_cancelled(hook_ctx, cancel_state, after_always, step_start)
                .with_started_at(started_at)
                .with_resolved_command(safe_command.to_string()),
        );
    }
    if let Err(err) = cancel_state.take_spawn_error(&step.name) {
        return finish_or_err(hook_ctx, cancel_state, after_always, step_start, err);
    }

    let result = match cmd_result {
        Ok(res) => res,
        Err(err) => {
            return finish_or_err(hook_ctx, cancel_state, after_always, step_start, err);
        }
    };

    let (masked_stdout, masked_stderr) = if step.behavior.sensitive {
        (None, None)
    } else {
        (
            Some(json_masker.mask(&result.stdout)),
            Some(json_masker.mask(&result.stderr)),
        )
    };

    if let Some(raw_reason) = result.termination_reason {
        let reason = match (raw_reason, effective_timeout) {
            (TerminationReason::Timeout(_), Some(configured)) => {
                TerminationReason::Timeout(configured)
            }
            _ => raw_reason,
        };
        let captured_stderr = (!result.stderr.is_empty()).then_some(result.stderr);
        let timeout_result = StepResult::failure(
            &step.name,
            step_start.elapsed(),
            format!("Command {}", reason.description()),
            captured_stderr,
        )
        .with_termination_reason(reason)
        .with_streams(masked_stdout, masked_stderr)
        .with_started_at(started_at)
        .with_resolved_command(safe_command.to_string());
        return Ok(finish_failure(
            hook_ctx,
            cancel_state,
            after_always,
            step_start,
            timeout_result,
        ));
    }

    if !result.success {
        let failure_result = StepResult::failure(
            &step.name,
            result.duration,
            format!("Command failed with exit code {:?}", result.exit_code),
            Some(result.stderr),
        )
        .with_exit_code(result.exit_code)
        .with_streams(masked_stdout, masked_stderr)
        .with_started_at(started_at)
        .with_resolved_command(safe_command.to_string());
        return Ok(finish_failure(
            hook_ctx,
            cancel_state,
            after_always,
            step_start,
            failure_result,
        ));
    }

    if after_always {
        let after_errors = run_after_hooks_always(
            hook_ctx,
            cancel_state,
            StepHookOutcome::Passed,
            result.exit_code,
            step_start,
        );
        if cancel_state.is_cancelled() {
            return Ok(
                build_cancelled_result(&step.name, cancel_state, step_start, after_errors)
                    .with_started_at(started_at)
                    .with_resolved_command(safe_command.to_string()),
            );
        }
        return Ok(StepResult::success(
            &step.name,
            result.duration,
            result.exit_code,
            if options.capture_output {
                Some(result.stdout)
            } else {
                None
            },
        )
        .with_streams(masked_stdout, masked_stderr)
        .with_started_at(started_at)
        .with_resolved_command(safe_command.to_string())
        .with_after_hook_errors(after_errors));
    }

    if let Some(early_result) =
        run_after_hooks_default(hook_ctx, cancel_state, step_start, result.exit_code)?
    {
        return Ok(early_result
            .with_started_at(started_at)
            .with_resolved_command(safe_command.to_string()));
    }

    Ok(StepResult::success(
        &step.name,
        result.duration,
        result.exit_code,
        if options.capture_output {
            Some(result.stdout)
        } else {
            None
        },
    )
    .with_streams(masked_stdout, masked_stderr)
    .with_started_at(started_at)
    .with_resolved_command(safe_command.to_string()))
}

struct HookExecutionContext<'a> {
    step: &'a ResolvedStep,
    project_root: &'a Path,
    context: &'a InterpolationContext,
    env: &'a HashMap<String, String>,
    options: &'a ExecutionOptions<'a>,
    effective_timeout: Option<Duration>,
    effective_no_output_timeout: Option<Duration>,
}

struct StepCancellationState {
    lock_guard: Option<Arc<Mutex<RunLockGuard>>>,
    interrupt_guard: Option<CancelSignalGuard>,
    spawn_hook: Option<SpawnHook>,
    spawn_error: Arc<Mutex<Option<String>>>,
    isolate_children: bool,
}

impl StepCancellationState {
    fn setup(
        step: &ResolvedStep,
        project_root: &Path,
        options: &ExecutionOptions<'_>,
        after_always: bool,
        has_timeouts: bool,
    ) -> Result<Self> {
        let use_run_lock =
            options.run_lock_override.unwrap_or(step.behavior.run_lock) && !options.dry_run;
        let needs_interrupt_guard =
            !use_run_lock && after_always && !step.hooks.after.is_empty() && !options.dry_run;
        let isolate_children = use_run_lock || needs_interrupt_guard || has_timeouts;

        let lock_guard = if use_run_lock {
            let workflow_name = options.run_lock_workflow.as_deref().unwrap_or("default");
            let guard = RunLockGuard::acquire(
                project_root,
                workflow_name,
                &step.name,
                options.run_lock_log_path.clone(),
            )?;
            Some(Arc::new(Mutex::new(guard)))
        } else {
            None
        };

        let interrupt_guard = needs_interrupt_guard.then(CancelSignalGuard::install);
        let spawn_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let spawn_hook = if let Some(ref guard) = lock_guard {
            Some(make_spawn_hook(guard, &spawn_error))
        } else if interrupt_guard.is_some() {
            Some(make_interrupt_spawn_hook())
        } else {
            None
        };

        Ok(Self {
            lock_guard,
            interrupt_guard,
            spawn_hook,
            spawn_error,
            isolate_children,
        })
    }

    fn is_cancelled(&self) -> bool {
        if let Some(ref guard) = self.lock_guard {
            match guard.lock() {
                Ok(locked) => locked.is_cancelled(),
                Err(err) => {
                    tracing::warn!("Run lock guard mutex poisoned while checking cancel: {err}");
                    false
                }
            }
        } else if self.interrupt_guard.is_some() {
            is_signal_cancelled()
        } else {
            false
        }
    }

    fn clear_active_child(&self) {
        if self.lock_guard.is_some() {
            clear_guard_child(&self.lock_guard);
        } else if self.interrupt_guard.is_some() {
            set_active_child_pgid(None);
        }
    }

    fn enter_teardown(&mut self) -> bool {
        self.spawn_hook = None;
        if let Some(ref guard) = self.lock_guard {
            match guard.lock() {
                Ok(mut locked) => {
                    if let Err(err) = locked.enter_teardown() {
                        tracing::warn!(
                            "Failed to mark run lock {} as tearing down: {err}",
                            locked.path().display()
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!("Run lock guard mutex poisoned while entering teardown: {err}");
                }
            }
            true
        } else {
            false
        }
    }

    fn is_teardown_cancelled(&self) -> bool {
        if let Some(ref guard) = self.lock_guard {
            match guard.lock() {
                Ok(locked) => locked.is_teardown_cancelled(),
                Err(err) => {
                    tracing::warn!(
                        "Run lock guard mutex poisoned while checking teardown cancel: {err}"
                    );
                    is_signal_cancelled()
                }
            }
        } else {
            is_signal_cancelled()
        }
    }

    fn make_teardown_spawn_hook(&self) -> SpawnHook {
        if let Some(ref guard) = self.lock_guard {
            make_teardown_lock_spawn_hook(guard)
        } else {
            make_interrupt_spawn_hook()
        }
    }

    fn clear_teardown_child(&self) {
        if let Some(ref guard) = self.lock_guard {
            match guard.lock() {
                Ok(mut locked) => locked.clear_teardown_child(),
                Err(err) => {
                    tracing::warn!(
                        "Run lock guard mutex poisoned while clearing teardown child: {err}"
                    );
                }
            }
        } else {
            set_active_child_pgid(None);
        }
    }

    fn take_spawn_error(&self, step_name: &str) -> Result<()> {
        take_spawn_error(&self.spawn_error, step_name)
    }

    fn release_for_cancelled_teardown(&mut self) -> (Option<String>, Option<CancelSignalGuard>) {
        self.spawn_hook = None;
        if let Some(guard_arc) = self.lock_guard.take() {
            let extracted = match guard_arc.lock() {
                Ok(mut locked) => (
                    Some(locked.lock_id().to_string()),
                    locked.take_signal_guard(),
                ),
                Err(err) => {
                    tracing::warn!(
                        "Run lock guard mutex poisoned while releasing cancelled lock: {err}"
                    );
                    (None, None)
                }
            };
            drop(guard_arc);
            extracted
        } else {
            (None, self.interrupt_guard.take())
        }
    }
}

fn build_cancelled_result(
    step_name: &str,
    cancel_state: &mut StepCancellationState,
    step_start: Instant,
    after_errors: Vec<String>,
) -> StepResult {
    let (cancel_lock_id, signal_guard) = cancel_state.release_for_cancelled_teardown();
    StepResult::cancelled(
        step_name,
        step_start.elapsed(),
        Some("Cancelled".to_string()),
        cancel_lock_id,
    )
    .with_cancel_signal_guard(signal_guard)
    .with_after_hook_errors(after_errors)
}

fn finish_cancelled(
    hook_ctx: &HookExecutionContext<'_>,
    cancel_state: &mut StepCancellationState,
    after_always: bool,
    step_start: Instant,
) -> StepResult {
    let after_errors = if after_always && !hook_ctx.step.hooks.after.is_empty() {
        let signal_already_received = is_signal_cancelled();
        let has_lock = cancel_state.enter_teardown();
        let expect_companion_sigterm = has_lock && !signal_already_received;
        begin_cancelled_teardown(expect_companion_sigterm);
        run_after_hooks_post_cancel(hook_ctx, cancel_state)
    } else {
        Vec::new()
    };
    let (cancel_lock_id, signal_guard) = cancel_state.release_for_cancelled_teardown();
    StepResult::cancelled(
        &hook_ctx.step.name,
        step_start.elapsed(),
        Some("Cancelled".to_string()),
        cancel_lock_id,
    )
    .with_cancel_signal_guard(signal_guard)
    .with_after_hook_errors(after_errors)
}

fn finish_failure(
    hook_ctx: &HookExecutionContext<'_>,
    cancel_state: &mut StepCancellationState,
    after_always: bool,
    step_start: Instant,
    result: StepResult,
) -> StepResult {
    if !after_always {
        return result;
    }
    let after_errors = run_after_hooks_always(
        hook_ctx,
        cancel_state,
        StepHookOutcome::Failed,
        result.exit_code,
        step_start,
    );
    if cancel_state.is_cancelled() {
        return build_cancelled_result(&hook_ctx.step.name, cancel_state, step_start, after_errors);
    }
    result.with_after_hook_errors(after_errors)
}

fn finish_or_err(
    hook_ctx: &HookExecutionContext<'_>,
    cancel_state: &mut StepCancellationState,
    after_always: bool,
    step_start: Instant,
    err: BivvyError,
) -> Result<StepResult> {
    if after_always {
        let after_errors = run_after_hooks_always(
            hook_ctx,
            cancel_state,
            StepHookOutcome::Failed,
            None,
            step_start,
        );
        if cancel_state.is_cancelled() {
            return Ok(build_cancelled_result(
                &hook_ctx.step.name,
                cancel_state,
                step_start,
                after_errors,
            ));
        }
        let masker = build_step_secret_masker(
            hook_ctx.env,
            hook_ctx.context,
            &hook_ctx.options.secret_patterns,
        );
        let safe_err = sanitize_step_error(&err, hook_ctx.step.behavior.sensitive, &masker);
        Ok(
            StepResult::failure(&hook_ctx.step.name, step_start.elapsed(), safe_err, None)
                .with_after_hook_errors(after_errors),
        )
    } else {
        Err(err)
    }
}

pub(crate) fn sanitize_step_error(
    err: &BivvyError,
    sensitive: bool,
    masker: &OutputMasker,
) -> String {
    match err {
        BivvyError::CommandFailed {
            command,
            code,
            source,
        } => {
            let safe_cmd = if sensitive {
                SENSITIVE_COMMAND_PLACEHOLDER.to_string()
            } else {
                masker.mask(command)
            };
            let suffix = source
                .as_ref()
                .map(|e| format!(" ({}: {})", e.kind(), masker.mask(&e.to_string())))
                .unwrap_or_default();
            format!(
                "Command failed with exit code {:?}: {}{}",
                code, safe_cmd, suffix
            )
        }
        _ => masker.mask(&err.to_string()),
    }
}

fn run_before_hooks(
    hook_ctx: &HookExecutionContext<'_>,
    cancel_state: &mut StepCancellationState,
    after_always: bool,
    step_start: Instant,
) -> Result<Option<StepResult>> {
    let masker = build_hook_masker(hook_ctx, hook_ctx.env);
    for hook in &hook_ctx.step.hooks.before {
        if cancel_state.is_cancelled() {
            return Ok(Some(finish_cancelled(
                hook_ctx,
                cancel_state,
                after_always,
                step_start,
            )));
        }
        let Some(hook_timeout) = remaining_step_timeout(hook_ctx.effective_timeout, step_start)
        else {
            let reason =
                TerminationReason::Timeout(hook_ctx.effective_timeout.unwrap_or(Duration::ZERO));
            let timeout_result = StepResult::failure(
                &hook_ctx.step.name,
                step_start.elapsed(),
                format!("Command {}", reason.description()),
                None,
            )
            .with_termination_reason(reason);
            return Ok(Some(finish_failure(
                hook_ctx,
                cancel_state,
                after_always,
                step_start,
                timeout_result,
            )));
        };
        let hook_cmd = match resolve_string(hook, hook_ctx.context) {
            Ok(cmd) => cmd,
            Err(err) => {
                return finish_or_err(hook_ctx, cancel_state, after_always, step_start, err)
                    .map(Some);
            }
        };
        let hook_result = execute_hook(
            &hook_cmd,
            HookCommandParams {
                cwd: hook_ctx.project_root,
                env: hook_ctx.env,
                isolate_process_group: cancel_state.isolate_children,
                on_spawn: cancel_state.spawn_hook.clone(),
                timeout: hook_timeout,
                no_output_timeout: hook_ctx.effective_no_output_timeout,
                sensitive: hook_ctx.step.behavior.sensitive,
                masker: &masker,
            },
        );
        cancel_state.clear_active_child();
        if cancel_state.is_cancelled() {
            return Ok(Some(finish_cancelled(
                hook_ctx,
                cancel_state,
                after_always,
                step_start,
            )));
        }
        if let Err(err) = cancel_state.take_spawn_error(&hook_ctx.step.name) {
            return finish_or_err(hook_ctx, cancel_state, after_always, step_start, err).map(Some);
        }
        match hook_result {
            Ok(termination) => {
                if let Some(terminated) = hook_termination_result(
                    termination,
                    &hook_ctx.step.name,
                    &hook_cmd,
                    step_start,
                    hook_ctx.effective_timeout,
                    hook_ctx.step.behavior.sensitive,
                    &masker,
                ) {
                    return Ok(Some(finish_failure(
                        hook_ctx,
                        cancel_state,
                        after_always,
                        step_start,
                        terminated,
                    )));
                }
            }
            Err(err) => {
                return finish_or_err(hook_ctx, cancel_state, after_always, step_start, err)
                    .map(Some);
            }
        }
    }
    Ok(None)
}

fn run_after_hooks_default(
    hook_ctx: &HookExecutionContext<'_>,
    cancel_state: &mut StepCancellationState,
    step_start: Instant,
    exit_code: Option<i32>,
) -> Result<Option<StepResult>> {
    if hook_ctx.step.hooks.after.is_empty() {
        if cancel_state.is_cancelled() {
            return Ok(Some(finish_cancelled(
                hook_ctx,
                cancel_state,
                false,
                step_start,
            )));
        }
        return Ok(None);
    }

    let after_env = build_after_hook_env(
        hook_ctx.env,
        &hook_ctx.step.name,
        StepHookOutcome::Passed,
        exit_code,
    );
    let mut after_context = hook_ctx.context.clone();
    after_context.env = after_env.clone();
    let masker = build_hook_masker(hook_ctx, &after_env);

    for hook in &hook_ctx.step.hooks.after {
        if cancel_state.is_cancelled() {
            return Ok(Some(finish_cancelled(
                hook_ctx,
                cancel_state,
                false,
                step_start,
            )));
        }
        let Some(hook_timeout) = remaining_step_timeout(hook_ctx.effective_timeout, step_start)
        else {
            let reason =
                TerminationReason::Timeout(hook_ctx.effective_timeout.unwrap_or(Duration::ZERO));
            return Ok(Some(
                StepResult::failure(
                    &hook_ctx.step.name,
                    step_start.elapsed(),
                    format!("Command {}", reason.description()),
                    None,
                )
                .with_termination_reason(reason),
            ));
        };
        let hook_cmd = resolve_string(hook, &after_context)?;
        let hook_result = execute_hook(
            &hook_cmd,
            HookCommandParams {
                cwd: hook_ctx.project_root,
                env: &after_env,
                isolate_process_group: cancel_state.isolate_children,
                on_spawn: cancel_state.spawn_hook.clone(),
                timeout: hook_timeout,
                no_output_timeout: hook_ctx.effective_no_output_timeout,
                sensitive: hook_ctx.step.behavior.sensitive,
                masker: &masker,
            },
        );
        cancel_state.clear_active_child();
        if cancel_state.is_cancelled() {
            return Ok(Some(finish_cancelled(
                hook_ctx,
                cancel_state,
                false,
                step_start,
            )));
        }
        cancel_state.take_spawn_error(&hook_ctx.step.name)?;
        if let Some(terminated) = hook_termination_result(
            hook_result?,
            &hook_ctx.step.name,
            &hook_cmd,
            step_start,
            hook_ctx.effective_timeout,
            hook_ctx.step.behavior.sensitive,
            &masker,
        ) {
            return Ok(Some(terminated));
        }
    }

    if cancel_state.is_cancelled() {
        return Ok(Some(finish_cancelled(
            hook_ctx,
            cancel_state,
            false,
            step_start,
        )));
    }
    Ok(None)
}

fn run_after_hooks_always(
    hook_ctx: &HookExecutionContext<'_>,
    cancel_state: &StepCancellationState,
    outcome: StepHookOutcome,
    exit_code: Option<i32>,
    step_start: Instant,
) -> Vec<String> {
    if hook_ctx.step.hooks.after.is_empty() {
        return Vec::new();
    }

    let after_env = build_after_hook_env(hook_ctx.env, &hook_ctx.step.name, outcome, exit_code);
    let mut after_context = hook_ctx.context.clone();
    after_context.env = after_env.clone();
    let masker = build_hook_masker(hook_ctx, &after_env);
    let mut errors = Vec::new();
    let enforce_step_timeout = outcome == StepHookOutcome::Passed;

    for hook in &hook_ctx.step.hooks.after {
        if cancel_state.is_cancelled() {
            break;
        }
        let hook_timeout = if enforce_step_timeout {
            match remaining_step_timeout(hook_ctx.effective_timeout, step_start) {
                Some(remaining) => remaining,
                None => {
                    let reason = TerminationReason::Timeout(
                        hook_ctx.effective_timeout.unwrap_or(Duration::ZERO),
                    );
                    errors.push(format!("After hook {}", reason.description()));
                    break;
                }
            }
        } else {
            None
        };
        let hook_cmd = match resolve_string(hook, &after_context) {
            Ok(cmd) => cmd,
            Err(err) => {
                let message = if hook_ctx.step.behavior.sensitive {
                    "After hook failed ([SENSITIVE])".to_string()
                } else {
                    masker.mask(&err.to_string())
                };
                errors.push(message);
                continue;
            }
        };

        let hook_result = execute_hook(
            &hook_cmd,
            HookCommandParams {
                cwd: hook_ctx.project_root,
                env: &after_env,
                isolate_process_group: cancel_state.isolate_children,
                on_spawn: cancel_state.spawn_hook.clone(),
                timeout: hook_timeout,
                no_output_timeout: hook_ctx.effective_no_output_timeout,
                sensitive: hook_ctx.step.behavior.sensitive,
                masker: &masker,
            },
        );
        cancel_state.clear_active_child();
        if cancel_state.is_cancelled() {
            break;
        }
        match hook_result {
            Ok(Some((raw_reason, _))) => {
                let reason = normalize_termination_reason(raw_reason, hook_ctx.effective_timeout);
                errors.push(format_hook_termination_message(
                    &hook_cmd,
                    reason,
                    hook_ctx.step.behavior.sensitive,
                    &masker,
                ));
                if enforce_step_timeout && matches!(reason, TerminationReason::Timeout(_)) {
                    break;
                }
            }
            Ok(None) => {}
            Err(err) => {
                errors.push(extract_hook_error_message(
                    err,
                    hook_ctx.step.behavior.sensitive,
                    &masker,
                ));
            }
        }
    }

    errors
}

fn run_after_hooks_post_cancel(
    hook_ctx: &HookExecutionContext<'_>,
    cancel_state: &StepCancellationState,
) -> Vec<String> {
    if hook_ctx.step.hooks.after.is_empty() {
        return Vec::new();
    }

    let after_env = build_after_hook_env(
        hook_ctx.env,
        &hook_ctx.step.name,
        StepHookOutcome::Cancelled,
        None,
    );
    let mut after_context = hook_ctx.context.clone();
    after_context.env = after_env.clone();
    let masker = build_hook_masker(hook_ctx, &after_env);
    let spawn_hook = cancel_state.make_teardown_spawn_hook();
    let mut errors = Vec::new();

    for hook in &hook_ctx.step.hooks.after {
        if cancel_state.is_teardown_cancelled() {
            break;
        }
        let hook_cmd = match resolve_string(hook, &after_context) {
            Ok(cmd) => cmd,
            Err(err) => {
                let message = if hook_ctx.step.behavior.sensitive {
                    "After hook failed ([SENSITIVE])".to_string()
                } else {
                    masker.mask(&err.to_string())
                };
                errors.push(message);
                continue;
            }
        };

        let hook_result = execute_hook(
            &hook_cmd,
            HookCommandParams {
                cwd: hook_ctx.project_root,
                env: &after_env,
                isolate_process_group: true,
                on_spawn: Some(spawn_hook.clone()),
                timeout: None,
                no_output_timeout: hook_ctx.effective_no_output_timeout,
                sensitive: hook_ctx.step.behavior.sensitive,
                masker: &masker,
            },
        );
        cancel_state.clear_teardown_child();
        if cancel_state.is_teardown_cancelled() {
            break;
        }
        match hook_result {
            Ok(Some((raw_reason, _))) => {
                let reason = normalize_termination_reason(raw_reason, hook_ctx.effective_timeout);
                errors.push(format_hook_termination_message(
                    &hook_cmd,
                    reason,
                    hook_ctx.step.behavior.sensitive,
                    &masker,
                ));
            }
            Ok(None) => {}
            Err(err) => {
                errors.push(extract_hook_error_message(
                    err,
                    hook_ctx.step.behavior.sensitive,
                    &masker,
                ));
            }
        }
    }

    errors
}

fn extract_hook_error_message(err: BivvyError, sensitive: bool, masker: &OutputMasker) -> String {
    if sensitive {
        return "Hook failed ([SENSITIVE])".to_string();
    }
    match err {
        BivvyError::StepExecutionError { message, .. } => masker.mask(&message),
        other => masker.mask(&other.to_string()),
    }
}

fn build_after_hook_env(
    base_env: &HashMap<String, String>,
    step_name: &str,
    outcome: StepHookOutcome,
    exit_code: Option<i32>,
) -> HashMap<String, String> {
    let mut env = base_env.clone();
    env.insert(STEP_OUTCOME_ENV.to_string(), outcome.as_str().to_string());
    env.insert(STEP_NAME_ENV.to_string(), step_name.to_string());
    match exit_code {
        Some(code) => {
            env.insert(STEP_EXIT_CODE_ENV.to_string(), code.to_string());
        }
        None => {
            env.remove(STEP_EXIT_CODE_ENV);
        }
    }
    env
}

fn build_hook_masker(
    hook_ctx: &HookExecutionContext<'_>,
    env: &HashMap<String, String>,
) -> OutputMasker {
    let matcher = SecretMatcher::with_builtins_and_custom(&hook_ctx.options.secret_patterns);
    let mut masker = OutputMasker::new();
    for (key, value) in env.iter().chain(hook_ctx.context.given_values()) {
        if key != "PWD" && key != "OLDPWD" && matcher.is_secret(key) {
            masker.add_secret(value);
        }
    }
    masker
}

fn make_interrupt_spawn_hook() -> SpawnHook {
    SpawnHook::new(move |child_pid: u32| {
        let pgid = cfg!(unix).then_some(child_pid);
        set_active_child_pgid(pgid);
        !is_signal_cancelled()
    })
}

fn make_teardown_lock_spawn_hook(guard: &Arc<Mutex<RunLockGuard>>) -> SpawnHook {
    let guard = Arc::clone(guard);
    SpawnHook::new(move |child_pid: u32| {
        let pgid = cfg!(unix).then_some(child_pid);
        match guard.lock() {
            Ok(mut locked) => {
                if let Err(err) = locked.register_teardown_child(child_pid, pgid) {
                    tracing::warn!(
                        "Failed to record teardown child pid {child_pid} in run lock {}: {err}",
                        locked.path().display()
                    );
                    set_active_child_pgid(pgid);
                }
                !locked.is_teardown_cancelled()
            }
            Err(err) => {
                tracing::warn!(
                    "Run lock guard mutex poisoned while tracking teardown child {child_pid}: {err}"
                );
                set_active_child_pgid(pgid);
                !is_signal_cancelled()
            }
        }
    })
}

fn make_spawn_hook(
    guard: &Arc<Mutex<RunLockGuard>>,
    spawn_error: &Arc<Mutex<Option<String>>>,
) -> SpawnHook {
    let guard = Arc::clone(guard);
    let spawn_error = Arc::clone(spawn_error);
    SpawnHook::new(move |child_pid: u32| {
        let mut locked = match guard.lock() {
            Ok(g) => g,
            Err(err) => {
                tracing::warn!(
                    "Run lock guard mutex poisoned while registering child {child_pid}: {err}"
                );
                if let Ok(mut slot) = spawn_error.lock() {
                    *slot = Some(format!(
                        "run lock state poisoned while tracking child {child_pid}"
                    ));
                }
                return false;
            }
        };
        let pgid = cfg!(unix).then_some(child_pid);
        if let Err(err) = locked.register_child(child_pid, pgid) {
            tracing::warn!(
                "Failed to record child pid {child_pid} in run lock {}: {err}",
                locked.path().display()
            );
            if let Ok(mut slot) = spawn_error.lock() {
                *slot = Some(format!("failed to record child process in run lock: {err}"));
            }
            return false;
        }
        !locked.is_cancelled()
    })
}

fn take_spawn_error(spawn_error: &Arc<Mutex<Option<String>>>, step_name: &str) -> Result<()> {
    let message = match spawn_error.lock() {
        Ok(mut slot) => slot.take(),
        Err(err) => Some(format!("run lock spawn error mutex poisoned: {err}")),
    };
    if let Some(message) = message {
        return Err(BivvyError::StepExecutionError {
            step: step_name.to_string(),
            message,
        });
    }
    Ok(())
}

fn clear_guard_child(guard: &Option<Arc<Mutex<RunLockGuard>>>) {
    if let Some(ref g) = guard {
        match g.lock() {
            Ok(mut locked) => locked.clear_child(),
            Err(err) => {
                tracing::warn!("Run lock guard mutex poisoned while clearing child: {err}");
            }
        }
    }
}

fn remaining_step_timeout(
    effective_timeout: Option<Duration>,
    step_start: Instant,
) -> Option<Option<Duration>> {
    match effective_timeout {
        None => Some(None),
        Some(limit) => {
            let remaining = limit.saturating_sub(step_start.elapsed());
            if remaining.is_zero() {
                None
            } else {
                Some(Some(remaining))
            }
        }
    }
}

fn normalize_termination_reason(
    raw_reason: TerminationReason,
    effective_timeout: Option<Duration>,
) -> TerminationReason {
    match (raw_reason, effective_timeout) {
        (TerminationReason::Timeout(_), Some(configured)) => TerminationReason::Timeout(configured),
        _ => raw_reason,
    }
}

fn format_hook_termination_message(
    hook_cmd: &str,
    reason: TerminationReason,
    sensitive: bool,
    masker: &OutputMasker,
) -> String {
    if sensitive {
        format!("Hook ([SENSITIVE]) {}", reason.description())
    } else {
        masker.mask(&format!("Hook '{}' {}", hook_cmd, reason.description()))
    }
}

fn hook_termination_result(
    termination: Option<(TerminationReason, String)>,
    step_name: &str,
    hook_cmd: &str,
    step_start: Instant,
    effective_timeout: Option<Duration>,
    sensitive: bool,
    masker: &OutputMasker,
) -> Option<StepResult> {
    let (raw_reason, stderr) = termination?;
    let reason = normalize_termination_reason(raw_reason, effective_timeout);
    let message = format_hook_termination_message(hook_cmd, reason, sensitive, masker);
    let output = if sensitive || stderr.is_empty() {
        None
    } else {
        Some(masker.mask(&stderr))
    };
    Some(
        StepResult::failure(step_name, step_start.elapsed(), message, output)
            .with_termination_reason(reason),
    )
}

struct HookCommandParams<'a> {
    cwd: &'a Path,
    env: &'a HashMap<String, String>,
    isolate_process_group: bool,
    on_spawn: Option<SpawnHook>,
    timeout: Option<Duration>,
    no_output_timeout: Option<Duration>,
    sensitive: bool,
    masker: &'a OutputMasker,
}

fn execute_hook(
    command: &str,
    params: HookCommandParams<'_>,
) -> Result<Option<(TerminationReason, String)>> {
    let options = CommandOptions {
        cwd: Some(params.cwd.to_path_buf()),
        env: params.env.clone(),
        capture_stdout: true,
        capture_stderr: true,
        stdin_null: true,
        timeout: params.timeout,
        no_output_timeout: params.no_output_timeout,
        isolate_process_group: params.isolate_process_group,
        on_spawn: params.on_spawn,
    };

    let result = execute(command, &options)?;

    if let Some(reason) = result.termination_reason {
        return Ok(Some((reason, result.stderr)));
    }

    if !result.success {
        let message = if params.sensitive {
            "Hook failed ([SENSITIVE])".to_string()
        } else {
            let trimmed_stderr = result.stderr.trim();
            let raw = if trimmed_stderr.is_empty() {
                format!(
                    "Hook '{}' failed with exit code {:?}",
                    command, result.exit_code
                )
            } else {
                format!("Hook '{}' failed: {}", command, result.stderr)
            };
            params.masker.mask(&raw)
        };
        return Err(BivvyError::StepExecutionError {
            step: "hook".to_string(),
            message,
        });
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steps::resolved::{
        ResolvedBehavior, ResolvedEnvironmentVars, ResolvedExecution, ResolvedHooks,
        ResolvedOutput, ResolvedScoping,
    };
    use std::fs;
    use tempfile::TempDir;

    fn make_step(command: &str) -> ResolvedStep {
        ResolvedStep {
            name: "test".to_string(),
            title: "Test Step".to_string(),
            description: None,
            depends_on: vec![],
            requires: vec![],
            inputs: HashMap::new(),
            satisfied_when: vec![],
            execution: ResolvedExecution {
                command: command.to_string(),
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
    fn execute_step_runs_command() {
        let temp = TempDir::new().unwrap();
        let step = make_step("echo hello");
        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(!result.skipped);
        assert!(result.output.unwrap().contains("hello"));
    }

    #[test]
    fn execute_step_dry_run() {
        let temp = TempDir::new().unwrap();
        let step = make_step("rm -rf /");

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            dry_run: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(result.output.unwrap().contains("Would run"));
    }

    #[test]
    fn execute_step_merges_env() {
        let temp = TempDir::new().unwrap();

        let mut step = make_step(if cfg!(windows) {
            "echo %STEP_VAR%"
        } else {
            "echo $STEP_VAR"
        });
        step.env_vars
            .env
            .insert("STEP_VAR".to_string(), "step_value".to_string());

        let mut process_env = HashMap::new();
        process_env.insert("UNRELATED_VAR".to_string(), "unrelated".to_string());

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &process_env,
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(result.output.unwrap().contains("step_value"));
    }

    /// Bug fix: shell-exported env vars (`FOO=bar bivvy run`) must override
    /// values declared in `step.env`, matching how Make/npm/Docker handle
    /// command-line env overrides.
    #[test]
    #[cfg(unix)]
    fn process_env_overrides_step_env() {
        let temp = TempDir::new().unwrap();

        let mut step = make_step("echo $SERVICE_URL");
        step.env_vars
            .env
            .insert("SERVICE_URL".to_string(), "from_step".to_string());

        let mut process_env = HashMap::new();
        process_env.insert("SERVICE_URL".to_string(), "from_shell".to_string());

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &process_env,
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        let output = result.output.unwrap();
        assert!(
            output.contains("from_shell"),
            "expected shell value to win, got: {}",
            output
        );
        assert!(
            !output.contains("from_step"),
            "step value should have been shadowed, got: {}",
            output
        );
    }

    /// Process env should also win over the YAML base env (which represents
    /// global `settings.env_vars` and the active workflow's `env`).
    #[test]
    #[cfg(unix)]
    fn process_env_overrides_base_env() {
        let temp = TempDir::new().unwrap();
        let step = make_step("echo $API_HOST");

        let mut base_env = HashMap::new();
        base_env.insert("API_HOST".to_string(), "from_yaml".to_string());

        let mut process_env = HashMap::new();
        process_env.insert("API_HOST".to_string(), "from_shell".to_string());

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &base_env,
            &process_env,
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(result.output.unwrap().contains("from_shell"));
    }

    /// When the shell does NOT set a variable, step env should still win
    /// over the YAML base env — step is more specific than global/workflow.
    #[test]
    #[cfg(unix)]
    fn step_env_overrides_base_env_when_shell_silent() {
        let temp = TempDir::new().unwrap();

        let mut step = make_step("echo $LOG_LEVEL");
        step.env_vars
            .env
            .insert("LOG_LEVEL".to_string(), "debug".to_string());

        let mut base_env = HashMap::new();
        base_env.insert("LOG_LEVEL".to_string(), "info".to_string());

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &base_env,
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(result.output.unwrap().contains("debug"));
    }

    /// Verify the InterpolationContext.env is populated from the merged
    /// runtime env so `${VAR}` in command strings resolves against shell +
    /// step + base env, not an empty map.
    #[test]
    #[cfg(unix)]
    fn interpolation_resolves_against_merged_env() {
        let temp = TempDir::new().unwrap();
        let step = make_step("echo resolved-${SHELL_PROVIDED}");

        let mut process_env = HashMap::new();
        process_env.insert("SHELL_PROVIDED".to_string(), "yes".to_string());

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &process_env,
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(result.output.unwrap().contains("resolved-yes"));
    }

    #[test]
    fn execute_step_runs_hooks() {
        let temp = TempDir::new().unwrap();

        let mut step = make_step("echo main");
        step.hooks.before = vec!["echo before".to_string()];
        step.hooks.after = vec!["echo after".to_string()];

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();
        assert!(result.success);
    }

    #[test]
    fn execute_step_fails_on_hook_failure() {
        let temp = TempDir::new().unwrap();

        let mut step = make_step("echo main");
        step.hooks.before = vec!["exit 1".to_string()];

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        );
        assert!(result.is_err());
    }

    #[test]
    fn hooks_execute_in_order() {
        let temp = TempDir::new().unwrap();
        let order_file = temp.path().join("order.txt");

        let mut step = make_step(&format!("echo main >> {}", order_file.display()));
        step.hooks.before = vec![
            format!("echo before1 >> {}", order_file.display()),
            format!("echo before2 >> {}", order_file.display()),
        ];
        step.hooks.after = vec![format!("echo after1 >> {}", order_file.display())];

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        let content = fs::read_to_string(&order_file).unwrap();
        let lines: Vec<_> = content.lines().map(|l| l.trim()).collect();

        assert_eq!(lines, vec!["before1", "before2", "main", "after1"]);
    }

    #[test]
    fn before_hook_failure_stops_execution() {
        let temp = TempDir::new().unwrap();
        let marker = temp.path().join("ran.txt");

        let mut step = make_step(&format!("touch {}", marker.display()));
        step.hooks.before = vec!["exit 1".to_string()];

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        );

        assert!(result.is_err());
        assert!(!marker.exists());
    }

    #[test]
    fn after_hooks_skipped_on_command_failure() {
        let temp = TempDir::new().unwrap();
        let marker = temp.path().join("after-ran.txt");

        let mut step = make_step("exit 1");
        step.hooks.after = vec![format!("touch {}", marker.display())];

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(!result.success);
        assert!(!marker.exists());
    }

    #[test]
    #[cfg(unix)]
    fn hooks_receive_step_env() {
        let temp = TempDir::new().unwrap();
        let output_file = temp.path().join("env.txt");

        let mut step = make_step("echo done");
        step.env_vars
            .env
            .insert("HOOK_VAR".to_string(), "hook_value".to_string());
        step.hooks.before = vec![format!("echo $HOOK_VAR >> {}", output_file.display())];

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        let content = fs::read_to_string(&output_file).unwrap();
        assert!(content.contains("hook_value"));
    }

    #[test]
    fn execute_step_rejects_empty_command() {
        let temp = TempDir::new().unwrap();
        let step = make_step("");
        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        );

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("empty"), "error was: {}", err);
    }

    #[test]
    fn execute_step_rejects_whitespace_only_command() {
        let temp = TempDir::new().unwrap();
        let step = make_step("   ");
        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        );

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("empty"), "error was: {}", err);
    }

    #[test]
    fn step_status_is_terminal() {
        assert!(!StepStatus::Pending.is_terminal());
        assert!(!StepStatus::Running.is_terminal());
        assert!(StepStatus::Completed.is_terminal());
        assert!(StepStatus::Failed.is_terminal());
        assert!(StepStatus::Skipped.is_terminal());
    }

    #[test]
    fn step_status_display_char() {
        assert_eq!(StepStatus::Completed.display_char(), '✓');
        assert_eq!(StepStatus::Failed.display_char(), '✗');
        assert_eq!(StepStatus::Skipped.display_char(), '⊘');
    }

    #[test]
    fn step_status_display() {
        assert_eq!(format!("{}", StepStatus::Pending), "pending");
        assert_eq!(format!("{}", StepStatus::Completed), "completed");
    }

    #[test]
    fn step_result_status() {
        let result = StepResult::success("test", Duration::from_secs(1), Some(0), None);
        assert_eq!(result.status(), StepStatus::Completed);

        let result = StepResult::failure("test", Duration::from_secs(1), "error".to_string(), None);
        assert_eq!(result.status(), StepStatus::Failed);

        let check_result = crate::checks::CheckResult::passed("already done");
        let result = StepResult::skipped("test", check_result);
        assert_eq!(result.status(), StepStatus::Skipped);
    }

    #[test]
    fn was_check_passed_distinguishes_check_only_results() {
        let check_result = crate::checks::CheckResult::passed("done");
        assert!(StepResult::check_passed("a", check_result.clone()).was_check_passed());

        assert!(
            !StepResult::success("a", Duration::from_secs(1), Some(0), None).was_check_passed()
        );
        assert!(
            !StepResult::failure("a", Duration::from_secs(1), "boom".into(), None)
                .was_check_passed()
        );
        assert!(!StepResult::skipped("a", check_result).was_check_passed());
    }

    #[test]
    fn actually_executed_only_for_real_runs() {
        let check_result = crate::checks::CheckResult::passed("done");

        assert!(
            StepResult::success("a", Duration::from_secs(1), Some(0), None).actually_executed()
        );
        assert!(
            StepResult::failure("a", Duration::from_secs(1), "boom".into(), None)
                .actually_executed()
        );

        assert!(!StepResult::check_passed("a", check_result.clone()).actually_executed());
        assert!(!StepResult::skipped("a", check_result).actually_executed());
    }

    #[test]
    fn step_result_summary_line_includes_status() {
        let result = StepResult::success("test", Duration::from_secs(1), Some(0), None);
        let line = result.summary_line();
        assert!(line.contains('✓'));
        assert!(line.contains("test"));
    }

    #[test]
    fn step_result_summary_line_skipped_shows_check_description() {
        let check_result = crate::checks::CheckResult::passed("rustc --version succeeded");
        let result = StepResult::skipped("rust", check_result);
        let line = result.summary_line();
        assert!(line.contains("rustc --version"), "got: {}", line);
        assert!(!line.contains("already complete"), "got: {}", line);
    }

    #[test]
    fn step_result_summary_line_skipped_without_check_result() {
        let mut result =
            StepResult::skipped("test", crate::checks::CheckResult::passed("User declined"));
        result.check_result = None;
        let line = result.summary_line();
        assert!(line.contains("already complete"), "got: {}", line);
    }

    #[test]
    fn step_result_recovery_detail_defaults_none() {
        let success = StepResult::success("test", Duration::from_secs(1), Some(0), None);
        assert!(success.recovery_detail.is_none());

        let failure =
            StepResult::failure("test", Duration::from_secs(1), "error".to_string(), None);
        assert!(failure.recovery_detail.is_none());

        let check_result = crate::checks::CheckResult::passed("done");
        let skipped = StepResult::skipped("test", check_result);
        assert!(skipped.recovery_detail.is_none());
    }

    #[test]
    fn format_duration_formats_correctly() {
        assert_eq!(format_duration(Duration::from_millis(500)), "500ms");
        assert_eq!(format_duration(Duration::from_secs(5)), "5.0s");
        assert_eq!(format_duration(Duration::from_secs(65)), "1m 5s");
    }

    #[test]
    fn execute_step_resolves_template_inputs() {
        let temp = TempDir::new().unwrap();
        let mut step = make_step("echo ${bump}");
        step.inputs.insert("bump".to_string(), "minor".to_string());

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(result.output.unwrap().contains("minor"));
    }

    #[test]
    fn execute_step_inputs_available_in_dry_run() {
        let temp = TempDir::new().unwrap();
        let mut step = make_step("cargo set-version --bump ${bump}");
        step.inputs.insert("bump".to_string(), "patch".to_string());

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            dry_run: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(result
            .output
            .unwrap()
            .contains("cargo set-version --bump patch"),);
    }

    #[test]
    fn cancelled_step_status_and_result_properties() {
        assert!(StepStatus::Cancelled.is_terminal());
        assert_eq!(StepStatus::Cancelled.display_char(), '⊗');
        assert_eq!(StepStatus::Cancelled.label(), "Cancelled");
        assert_eq!(format!("{}", StepStatus::Cancelled), "cancelled");

        let result = StepResult::cancelled(
            "test-suite",
            Duration::from_millis(25),
            Some("Cancelled".to_string()),
            Some("lock123".to_string()),
        );
        assert_eq!(result.status(), StepStatus::Cancelled);
        assert!(!result.success);
        assert!(!result.skipped);
        assert!(result.cancelled);
        assert!(result.actually_executed());
        assert!(result.summary_line().contains("cancelled"));
    }

    fn file_exists_cmd(path: &Path, expected: bool) -> String {
        #[cfg(unix)]
        {
            if expected {
                format!("test -f '{}'", path.display())
            } else {
                format!("test ! -e '{}'", path.display())
            }
        }
        #[cfg(not(unix))]
        {
            if expected {
                format!("if not exist \"{}\" exit 1", path.display())
            } else {
                format!("if exist \"{}\" exit 1", path.display())
            }
        }
    }

    #[test]
    fn execute_step_with_run_lock_creates_and_removes_lock() {
        let temp = TempDir::new().unwrap();
        let lock_file = crate::runner::run_lock_path(temp.path());
        let mut step = make_step(&file_exists_cmd(&lock_file, true));
        step.behavior.run_lock = true;

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            run_lock_workflow: Some("commit-check".to_string()),
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(!lock_file.exists());
    }

    #[test]
    fn execute_step_run_lock_override_enables_lock_on_unlocked_step() {
        let temp = TempDir::new().unwrap();
        let lock_file = crate::runner::run_lock_path(temp.path());
        let mut step = make_step(&file_exists_cmd(&lock_file, true));
        step.behavior.run_lock = false;

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            run_lock_workflow: Some("commit-check".to_string()),
            run_lock_override: Some(true),
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(!lock_file.exists());
    }

    #[test]
    fn execute_step_run_lock_override_disables_lock_on_locked_step() {
        let temp = TempDir::new().unwrap();
        let lock_file = crate::runner::run_lock_path(temp.path());
        let mut step = make_step(&file_exists_cmd(&lock_file, false));
        step.behavior.run_lock = true;

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            run_lock_workflow: Some("commit-check".to_string()),
            run_lock_override: Some(false),
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(!lock_file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn execute_step_unlocked_hook_receives_null_stdin() {
        let temp = TempDir::new().unwrap();
        let mut step = make_step("true");
        step.behavior.run_lock = false;
        step.hooks.before = vec!["if read line; then exit 1; fi".to_string()];

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
    }

    #[cfg(unix)]
    #[test]
    fn execute_step_records_timeout_failure_with_reason_and_releases_run_lock() {
        let temp = TempDir::new().unwrap();
        let lock_file = crate::runner::run_lock_path(temp.path());
        let mut step = make_step("sleep 30");
        step.execution.timeout = Some(Duration::from_millis(250));
        step.behavior.run_lock = true;

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            run_lock_workflow: Some("gate".to_string()),
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert_eq!(result.status(), StepStatus::Failed);
        assert_eq!(
            result.termination_reason,
            Some(TerminationReason::Timeout(Duration::from_millis(250)))
        );
        assert_eq!(
            result.error.as_deref(),
            Some("Command timed out after 250ms")
        );
        assert!(!lock_file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn execute_step_records_no_output_watchdog_failure_with_reason() {
        let temp = TempDir::new().unwrap();
        let mut step = make_step("echo started; sleep 30");
        step.execution.no_output_timeout = Some(Duration::from_millis(250));

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert_eq!(result.status(), StepStatus::Failed);
        assert_eq!(
            result.termination_reason,
            Some(TerminationReason::NoOutput(Duration::from_millis(250)))
        );
        assert_eq!(
            result.error.as_deref(),
            Some("Command stopped after 250ms with no output")
        );
    }

    #[cfg(unix)]
    #[test]
    fn execute_step_timeout_override_can_disable_step_timeout() {
        let temp = TempDir::new().unwrap();
        let mut step = make_step("sleep 0.25 && echo done");
        step.execution.timeout = Some(Duration::from_millis(50));

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            timeout_override: Some(None),
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(result.output.unwrap().contains("done"));
    }

    #[cfg(unix)]
    #[test]
    fn execute_step_stops_hanging_before_hook_on_timeout() {
        let temp = TempDir::new().unwrap();
        let mut step = make_step("echo main");
        step.hooks.before = vec!["sleep 30".to_string()];
        step.execution.timeout = Some(Duration::from_millis(250));

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert_eq!(result.status(), StepStatus::Failed);
        assert_eq!(
            result.termination_reason,
            Some(TerminationReason::Timeout(Duration::from_millis(250)))
        );
        assert!(result
            .error
            .as_deref()
            .unwrap()
            .contains("timed out after 250ms"));
    }

    #[cfg(unix)]
    #[test]
    fn after_always_runs_after_hooks_on_command_timeout_preserving_termination_reason() {
        let temp = TempDir::new().unwrap();
        let out_file = temp.path().join("timeout-after.txt");

        let mut step = make_step("sleep 30");
        step.execution.timeout = Some(Duration::from_millis(200));
        step.hooks.after = vec![format!(
            "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > {}",
            out_file.display()
        )];
        step.hooks.after_always = Some(true);

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert_eq!(result.status(), StepStatus::Failed);
        assert_eq!(
            result.termination_reason,
            Some(TerminationReason::Timeout(Duration::from_millis(200)))
        );
        assert_eq!(
            result.error.as_deref(),
            Some("Command timed out after 200ms")
        );
        assert!(result.after_hook_errors.is_empty());
        assert_eq!(fs::read_to_string(&out_file).unwrap(), "failed|test|");
    }

    #[cfg(unix)]
    #[test]
    fn after_always_stops_hanging_after_hook_on_pass_with_timeout_and_no_output_timeout() {
        let temp = TempDir::new().unwrap();
        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let mut timeout_step = make_step("true");
        timeout_step.execution.timeout = Some(Duration::from_millis(250));
        timeout_step.hooks.after = vec!["sleep 30".to_string()];
        timeout_step.hooks.after_always = Some(true);

        let timeout_result = execute_step(
            &timeout_step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(timeout_result.success);
        assert_eq!(timeout_result.status(), StepStatus::Completed);
        assert_eq!(timeout_result.after_hook_errors.len(), 1);
        assert!(
            timeout_result.after_hook_errors[0].contains("timed out after 250ms"),
            "expected timeout message in after_hook_errors: {:?}",
            timeout_result.after_hook_errors
        );

        let second_marker = temp.path().join("second-after-ran.txt");
        let mut watchdog_step = make_step("true");
        watchdog_step.execution.no_output_timeout = Some(Duration::from_millis(250));
        watchdog_step.hooks.after = vec![
            "echo started; sleep 30".to_string(),
            format!("touch {}", second_marker.display()),
        ];
        watchdog_step.hooks.after_always = Some(true);

        let watchdog_result = execute_step(
            &watchdog_step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(watchdog_result.success);
        assert_eq!(watchdog_result.status(), StepStatus::Completed);
        assert_eq!(watchdog_result.after_hook_errors.len(), 1);
        assert!(
            watchdog_result.after_hook_errors[0].contains("stopped after 250ms with no output"),
            "expected no-output message in after_hook_errors: {:?}",
            watchdog_result.after_hook_errors
        );
        assert!(second_marker.exists());

        let mut failed_watchdog_step = make_step("exit 4");
        failed_watchdog_step.execution.no_output_timeout = Some(Duration::from_millis(250));
        failed_watchdog_step.hooks.after = vec!["sleep 30".to_string()];
        failed_watchdog_step.hooks.after_always = Some(true);

        let failed_result = execute_step(
            &failed_watchdog_step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(!failed_result.success);
        assert_eq!(failed_result.exit_code, Some(4));
        assert_eq!(failed_result.after_hook_errors.len(), 1);
        assert!(
            failed_result.after_hook_errors[0].contains("stopped after 250ms with no output"),
            "expected no-output message on failed step teardown: {:?}",
            failed_result.after_hook_errors
        );
    }

    #[cfg(unix)]
    #[test]
    fn after_always_runs_after_hooks_on_pass_with_outcome_env() {
        let temp = TempDir::new().unwrap();
        let out_file = temp.path().join("outcome.txt");

        let mut step = make_step("true");
        step.hooks.after = vec![format!(
            "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > {}",
            out_file.display()
        )];
        step.hooks.after_always = Some(true);

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert!(result.after_hook_errors.is_empty());
        assert_eq!(fs::read_to_string(&out_file).unwrap(), "passed|test|0");
    }

    #[cfg(unix)]
    #[test]
    fn after_always_runs_after_hooks_on_command_failure_with_outcome_env() {
        let temp = TempDir::new().unwrap();
        let out_file = temp.path().join("outcome.txt");

        let mut step = make_step("echo 'step boom' >&2; exit 7");
        step.hooks.after = vec![format!(
            "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > {}",
            out_file.display()
        )];
        step.hooks.after_always = Some(true);

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(!result.success);
        assert_eq!(result.exit_code, Some(7));
        assert!(result.output.as_deref().unwrap_or("").contains("step boom"));
        assert!(result.after_hook_errors.is_empty());
        assert_eq!(fs::read_to_string(&out_file).unwrap(), "failed|test|7");
    }

    #[cfg(unix)]
    #[test]
    fn after_always_runs_after_hooks_on_before_hook_failure() {
        let temp = TempDir::new().unwrap();
        let main_marker = temp.path().join("main-ran.txt");
        let after_file = temp.path().join("after-ran.txt");

        let mut step = make_step(&format!("touch {}", main_marker.display()));
        step.hooks.before = vec!["echo 'before boom' >&2; exit 3".to_string()];
        step.hooks.after = vec![format!(
            "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > {}",
            after_file.display()
        )];
        step.hooks.after_always = Some(true);

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(!result.success);
        assert!(!main_marker.exists());
        assert!(result
            .error
            .as_deref()
            .unwrap_or("")
            .contains("before boom"));
        assert!(result.after_hook_errors.is_empty());
        assert_eq!(fs::read_to_string(&after_file).unwrap(), "failed|test|");
    }

    #[cfg(unix)]
    #[test]
    fn after_hooks_skipped_on_before_hook_failure_by_default() {
        let temp = TempDir::new().unwrap();
        let after_marker = temp.path().join("after-ran.txt");

        let mut step = make_step("true");
        step.hooks.before = vec!["exit 1".to_string()];
        step.hooks.after = vec![format!("touch {}", after_marker.display())];

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        );

        assert!(result.is_err());
        assert!(!after_marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn after_always_reports_after_hook_failure_without_changing_failed_step_or_hiding_error() {
        let temp = TempDir::new().unwrap();
        let second_marker = temp.path().join("second-after.txt");

        let mut step = make_step("echo 'primary step error' >&2; exit 5");
        step.hooks.after = vec![
            "echo 'teardown broke' >&2; exit 2".to_string(),
            format!("touch {}", second_marker.display()),
        ];
        step.hooks.after_always = Some(true);

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(!result.success);
        assert_eq!(result.status(), StepStatus::Failed);
        assert_eq!(result.exit_code, Some(5));
        assert!(result
            .output
            .as_deref()
            .unwrap_or("")
            .contains("primary step error"));
        assert!(result
            .error
            .as_deref()
            .unwrap_or("")
            .contains("exit code Some(5)"));
        assert_eq!(result.after_hook_errors.len(), 1);
        assert!(result.after_hook_errors[0].contains("teardown broke"));
        assert!(second_marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn after_always_reports_after_hook_failure_without_changing_passed_step() {
        let temp = TempDir::new().unwrap();
        let second_marker = temp.path().join("second-after.txt");

        let mut step = make_step("echo ok");
        step.hooks.after = vec![
            "echo 'cleanup warning' >&2; exit 1".to_string(),
            format!("touch {}", second_marker.display()),
        ];
        step.hooks.after_always = Some(true);

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            capture_output: true,
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert_eq!(result.status(), StepStatus::Completed);
        assert!(result.error.is_none());
        assert_eq!(result.after_hook_errors.len(), 1);
        assert!(result.after_hook_errors[0].contains("cleanup warning"));
        assert!(second_marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn after_always_overrides_stale_outer_outcome_env_vars_and_supports_interpolation() {
        let temp = TempDir::new().unwrap();
        let out_file = temp.path().join("outcome.txt");

        let mut step = make_step("exit 1");
        step.hooks.after = vec![format!(
            "printf '%s|%s' \"$BIVVY_STEP_OUTCOME\" \"${{BIVVY_STEP_OUTCOME}}\" > {}",
            out_file.display()
        )];
        step.hooks.after_always = Some(true);

        let mut process_env = HashMap::new();
        process_env.insert(STEP_OUTCOME_ENV.to_string(), "passed".to_string());
        process_env.insert(STEP_EXIT_CODE_ENV.to_string(), "0".to_string());

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &process_env,
            &options,
            None,
        )
        .unwrap();

        assert!(!result.success);
        assert_eq!(fs::read_to_string(&out_file).unwrap(), "failed|failed");
    }

    #[cfg(unix)]
    #[test]
    fn after_always_masks_secret_values_and_redacts_sensitive_hook_errors() {
        let temp = TempDir::new().unwrap();

        let mut step = make_step("true");
        step.env_vars
            .env
            .insert("API_TOKEN".to_string(), "fake-secret-token-123".to_string());
        step.hooks.after = vec!["echo \"leaked $API_TOKEN\" >&2; exit 1".to_string()];
        step.hooks.after_always = Some(true);

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert_eq!(result.after_hook_errors.len(), 1);
        assert!(!result.after_hook_errors[0].contains("fake-secret-token-123"));
        assert!(result.after_hook_errors[0].contains("[REDACTED]"));

        let mut sensitive_step = make_step("true");
        sensitive_step.behavior.sensitive = true;
        sensitive_step.hooks.after = vec!["echo 'raw secret detail' >&2; exit 1".to_string()];
        sensitive_step.hooks.after_always = Some(true);

        let sensitive_result = execute_step(
            &sensitive_step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(sensitive_result.success);
        assert_eq!(sensitive_result.after_hook_errors.len(), 1);
        assert!(!sensitive_result.after_hook_errors[0].contains("raw secret detail"));
        assert!(sensitive_result.after_hook_errors[0].contains("[SENSITIVE]"));
    }

    #[cfg(unix)]
    #[test]
    fn default_after_hooks_receive_passed_outcome_env() {
        let temp = TempDir::new().unwrap();
        let out_file = temp.path().join("outcome.txt");

        let mut step = make_step("true");
        step.hooks.after = vec![format!(
            "printf '%s|%s|%s' \"$BIVVY_STEP_OUTCOME\" \"$BIVVY_STEP_NAME\" \"$BIVVY_STEP_EXIT_CODE\" > {}",
            out_file.display()
        )];

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert_eq!(fs::read_to_string(&out_file).unwrap(), "passed|test|0");
    }

    #[cfg(unix)]
    #[test]
    fn hook_failure_with_empty_stderr_reports_exit_code_and_masks_command_secrets() {
        let temp = TempDir::new().unwrap();

        let mut step = make_step("true");
        step.env_vars.env.insert(
            "API_TOKEN".to_string(),
            "fake-empty-stderr-secret".to_string(),
        );
        step.hooks.after = vec![
            "exit 3".to_string(),
            "test \"${API_TOKEN}\" = wrong || exit 4".to_string(),
        ];
        step.hooks.after_always = Some(true);

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions::default();

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert_eq!(result.after_hook_errors.len(), 2);
        assert_eq!(
            result.after_hook_errors[0],
            "Hook 'exit 3' failed with exit code Some(3)"
        );
        assert!(
            result.after_hook_errors[1].contains("failed with exit code Some(4)"),
            "expected exit code 4 in error: {}",
            result.after_hook_errors[1]
        );
        assert!(
            !result.after_hook_errors[1].contains("fake-empty-stderr-secret"),
            "secret value must be masked in error: {}",
            result.after_hook_errors[1]
        );
        assert!(
            result.after_hook_errors[1].contains("[REDACTED]"),
            "expected [REDACTED] placeholder in error: {}",
            result.after_hook_errors[1]
        );
    }

    #[cfg(unix)]
    #[test]
    fn after_always_masks_custom_secret_env_patterns() {
        let temp = TempDir::new().unwrap();

        let mut step = make_step("true");
        step.env_vars.env.insert(
            "MY_CUSTOM_CRED".to_string(),
            "fake-custom-cred-987".to_string(),
        );
        step.hooks.after = vec!["echo \"leaked $MY_CUSTOM_CRED\" >&2; exit 1".to_string()];
        step.hooks.after_always = Some(true);

        let ctx = InterpolationContext::new();
        let options = ExecutionOptions {
            secret_patterns: vec!["MY_CUSTOM_CRED".to_string()],
            ..Default::default()
        };

        let result = execute_step(
            &step,
            temp.path(),
            &ctx,
            &HashMap::new(),
            &HashMap::new(),
            &options,
            None,
        )
        .unwrap();

        assert!(result.success);
        assert_eq!(result.after_hook_errors.len(), 1);
        assert!(
            !result.after_hook_errors[0].contains("fake-custom-cred-987"),
            "custom secret value must be masked: {}",
            result.after_hook_errors[0]
        );
        assert!(
            result.after_hook_errors[0].contains("[REDACTED]"),
            "expected [REDACTED] in error: {}",
            result.after_hook_errors[0]
        );
    }

    #[test]
    fn execute_step_masks_secret_values_in_its_output() {
        let temp = TempDir::new().unwrap();
        let base_env = HashMap::from([("API_TOKEN".to_string(), "unit-secret".to_string())]);
        let run = |command: &str, dry_run: bool| {
            let options = ExecutionOptions {
                capture_output: true,
                dry_run,
                ..Default::default()
            };
            execute_step(
                &make_step(command),
                temp.path(),
                &InterpolationContext::new(),
                &base_env,
                &HashMap::new(),
                &options,
                None,
            )
            .unwrap()
            .output
            .unwrap()
        };

        assert_eq!(run("echo ${API_TOKEN}", false).trim_end(), "***");
        assert_eq!(
            run("echo ${API_TOKEN} >&2; exit 1", false).trim_end(),
            "***"
        );
        assert_eq!(run("echo ${API_TOKEN}", true), "Would run: echo ***");
    }

    #[test]
    fn sanitize_step_error_redacts_sensitive_command_and_masks_source() {
        let mut env = HashMap::new();
        env.insert("API_SECRET".to_string(), "unit-secret-alpha".to_string());
        let masker = build_step_secret_masker(&env, &InterpolationContext::new(), &[]);

        let err = BivvyError::CommandFailed {
            command: "deploy-sensitive --flag unit-secret-alpha".to_string(),
            code: Some(1),
            source: Some(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "missing unit-secret-alpha",
            )),
        };

        let sanitized = sanitize_step_error(&err, true, &masker);
        assert!(sanitized.contains(SENSITIVE_COMMAND_PLACEHOLDER));
        assert!(!sanitized.contains("deploy-sensitive"));
        assert!(!sanitized.contains("unit-secret-alpha"));
        assert!(sanitized.contains("***"));
    }

    #[test]
    fn sanitize_step_error_masks_non_sensitive_command_and_other_errors() {
        let mut env = HashMap::new();
        env.insert("API_TOKEN".to_string(), "unit-secret-beta".to_string());
        let masker = build_step_secret_masker(&env, &InterpolationContext::new(), &[]);

        let cmd_err = BivvyError::CommandFailed {
            command: "deploy --token unit-secret-beta".to_string(),
            code: Some(2),
            source: Some(std::io::Error::other("io unit-secret-beta")),
        };
        let sanitized_cmd = sanitize_step_error(&cmd_err, false, &masker);
        assert!(sanitized_cmd.contains("deploy --token ***"));
        assert!(!sanitized_cmd.contains("unit-secret-beta"));
        assert!(!sanitized_cmd.contains(SENSITIVE_COMMAND_PLACEHOLDER));

        let other_err = BivvyError::StepExecutionError {
            step: "deploy".to_string(),
            message: "failed with unit-secret-beta".to_string(),
        };
        let sanitized_other = sanitize_step_error(&other_err, true, &masker);
        assert!(!sanitized_other.contains("unit-secret-beta"));
        assert!(sanitized_other.contains("***"));
    }

    #[test]
    fn build_step_env_lenient_ignores_missing_required_env_file_and_merges_available() {
        let temp = TempDir::new().unwrap();
        let mut step = make_step("true");
        step.env_vars.env_file = Some(std::path::PathBuf::from(".env.missing"));
        step.env_vars.env_file_optional = false;
        step.env_vars
            .env
            .insert("STEP_VAR".to_string(), "from_step".to_string());
        step.env_vars
            .env
            .insert("SHARED".to_string(), "from_step".to_string());

        let mut base_env = HashMap::new();
        base_env.insert("BASE_VAR".to_string(), "from_base".to_string());
        base_env.insert("SHARED".to_string(), "from_base".to_string());

        let mut process_env = HashMap::new();
        process_env.insert("PROC_VAR".to_string(), "from_proc".to_string());

        assert!(build_step_env(&step, temp.path(), &base_env, &process_env).is_err());

        let lenient = build_step_env_lenient(&step, temp.path(), &base_env, &process_env);
        assert_eq!(
            lenient.get("BASE_VAR").map(String::as_str),
            Some("from_base")
        );
        assert_eq!(
            lenient.get("STEP_VAR").map(String::as_str),
            Some("from_step")
        );
        assert_eq!(
            lenient.get("PROC_VAR").map(String::as_str),
            Some("from_proc")
        );
        assert_eq!(lenient.get("SHARED").map(String::as_str), Some("from_step"));

        let env_file = temp.path().join(".env.present");
        std::fs::write(&env_file, "FILE_VAR=from_file\nSHARED=from_file\n").unwrap();
        step.env_vars.env_file = Some(std::path::PathBuf::from(".env.present"));
        process_env.insert("SHARED".to_string(), "from_proc".to_string());

        let merged = build_step_env_lenient(&step, temp.path(), &base_env, &process_env);
        assert_eq!(
            merged.get("FILE_VAR").map(String::as_str),
            Some("from_file")
        );
        assert_eq!(merged.get("SHARED").map(String::as_str), Some("from_proc"));
    }

    #[derive(Default)]
    struct EventRecorder {
        events: Mutex<Vec<String>>,
        refuses: bool,
        marker: Option<PathBuf>,
    }

    impl RunRecorder for EventRecorder {
        fn start(&self) -> Result<()> {
            let hook_ran = self.marker.as_ref().is_some_and(|marker| marker.exists());
            self.events
                .lock()
                .unwrap()
                .push(format!("start, hook ran: {hook_ran}"));
            if self.refuses {
                return Err(BivvyError::Io(std::io::Error::other("disk full")));
            }
            Ok(())
        }

        fn finish(&self, result: &Result<StepResult>) {
            let ending = match result {
                Ok(result) => result.status().to_string(),
                Err(_) => "error".to_string(),
            };
            self.events
                .lock()
                .unwrap()
                .push(format!("finish, {ending}"));
        }
    }

    fn run_recorded(step: &ResolvedStep, recorder: &Arc<EventRecorder>, dry_run: bool) -> bool {
        let temp = TempDir::new().unwrap();
        let options = ExecutionOptions {
            capture_output: true,
            dry_run,
            recorder: Some(recorder.clone()),
            ..Default::default()
        };
        let env = HashMap::new();
        let context = InterpolationContext::new();
        execute_step(step, temp.path(), &context, &env, &env, &options, None)
            .is_ok_and(|result| result.success)
    }

    #[test]
    fn recorder_is_told_before_the_first_hook_and_after_the_step() {
        let temp = TempDir::new().unwrap();
        let marker = temp.path().join("hook-ran");
        let recorder = Arc::new(EventRecorder {
            marker: Some(marker.clone()),
            ..Default::default()
        });
        let mut step = make_step("git --version");
        step.hooks.before = vec![format!("touch '{}'", marker.display())];

        assert!(run_recorded(&step, &recorder, false));

        assert_eq!(
            *recorder.events.lock().unwrap(),
            ["start, hook ran: false", "finish, completed"]
        );
    }

    #[test]
    fn recorder_is_told_about_failures_and_hook_errors() {
        let failing_command = make_step("exit 3");
        let mut failing_hook = make_step("git --version");
        failing_hook.hooks.before = vec!["exit 3".to_string()];

        for step in [failing_command, failing_hook] {
            let recorder = Arc::new(EventRecorder::default());
            assert!(!run_recorded(&step, &recorder, false));
            let events = recorder.events.lock().unwrap();
            assert_eq!(events.len(), 2, "{events:?}");
            assert!(
                ["finish, failed", "finish, error"].contains(&events[1].as_str()),
                "{events:?}"
            );
        }
    }

    #[test]
    fn step_does_not_run_when_the_recorder_refuses_or_in_a_dry_run() {
        let temp = TempDir::new().unwrap();
        let marker = temp.path().join("ran");
        let step = make_step(&format!("touch '{}'", marker.display()));
        let refusing = Arc::new(EventRecorder {
            refuses: true,
            ..Default::default()
        });
        let unused = Arc::new(EventRecorder::default());

        assert!(!run_recorded(&step, &refusing, false));
        assert!(run_recorded(&step, &unused, true));

        assert_eq!(refusing.events.lock().unwrap().len(), 1);
        assert!(unused.events.lock().unwrap().is_empty());
        assert!(!marker.exists());
    }
}
