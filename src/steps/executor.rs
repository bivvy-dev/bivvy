//! Step execution engine.
//!
//! Executes resolved steps with proper environment handling,
//! interpolation, and hook execution.

use crate::checks::CheckResult;
use crate::config::interpolation::{resolve_string, InterpolationContext};
use crate::error::{BivvyError, Result};
use crate::runner::run_lock::{CancelSignalGuard, RunLockGuard};
use crate::shell::{
    execute, execute_streaming, CommandOptions, OutputCallback, SpawnHook, TerminationReason,
};
use crate::steps::resolved::ResolvedStep;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

    /// Captured output (if available).
    pub output: Option<String>,

    /// Recovery detail (e.g., "succeeded on retry (attempt 2)", "skipped by user").
    pub recovery_detail: Option<String>,

    /// Reason the step was stopped early by timeout or no-output watchdog, if any.
    pub termination_reason: Option<TerminationReason>,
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
            recovery_detail: None,
            termination_reason: None,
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
            recovery_detail: None,
            termination_reason: None,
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
            recovery_detail: None,
            termination_reason: None,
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
            recovery_detail: None,
            termination_reason: None,
        }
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
            recovery_detail: detail,
            termination_reason: None,
        }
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
#[derive(Debug, Clone, Default)]
pub struct ExecutionOptions {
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
    let mut env = base_env.clone();

    if let Some(ref env_file_path) = step.env_vars.env_file {
        let resolved_path = project_root.join(env_file_path);
        if step.env_vars.env_file_optional {
            let file_env = crate::config::load_env_file_optional(&resolved_path);
            env.extend(file_env);
        } else {
            let file_env = crate::config::load_env_file(&resolved_path)?;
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
    options: &ExecutionOptions,
    output_callback: Option<OutputCallback>,
) -> Result<StepResult> {
    let context = &context.with_step_inputs(&step.inputs);

    let env = build_step_env(step, project_root, base_env, process_env)?;

    let mut ctx_with_env = context.clone();
    ctx_with_env.env = env.clone();
    let context = &ctx_with_env;

    if options.dry_run {
        let display = if step.behavior.sensitive {
            "Would run: [SENSITIVE]".to_string()
        } else {
            let command = resolve_string(&step.execution.command, context)?;
            format!("Would run: {}", command)
        };
        return Ok(StepResult::success(
            &step.name,
            Duration::ZERO,
            None,
            Some(display),
        ));
    }

    let command = resolve_string(&step.execution.command, context)?;

    if command.trim().is_empty() {
        return Err(BivvyError::StepExecutionError {
            step: step.name.clone(),
            message: "step has no command to execute (command is empty)".to_string(),
        });
    }

    let step_start = Instant::now();
    let effective_timeout = options.timeout_override.unwrap_or(step.execution.timeout);
    let effective_no_output_timeout = options
        .no_output_timeout_override
        .unwrap_or(step.execution.no_output_timeout);
    let use_run_lock =
        options.run_lock_override.unwrap_or(step.behavior.run_lock) && !options.dry_run;
    let isolate_process_group =
        use_run_lock || effective_timeout.is_some() || effective_no_output_timeout.is_some();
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

    let spawn_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let spawn_hook = lock_guard
        .as_ref()
        .map(|guard| make_spawn_hook(guard, &spawn_error));

    for hook in &step.hooks.before {
        if let Some(cancelled) = check_cancelled(&lock_guard, &step.name, step_start) {
            return Ok(cancelled);
        }
        let Some(hook_timeout) = remaining_step_timeout(effective_timeout, step_start) else {
            let reason = TerminationReason::Timeout(effective_timeout.unwrap_or(Duration::ZERO));
            return Ok(StepResult::failure(
                &step.name,
                step_start.elapsed(),
                format!("Command {}", reason.description()),
                None,
            )
            .with_termination_reason(reason));
        };
        let hook_cmd = resolve_string(hook, context)?;
        let hook_result = execute_hook(
            &hook_cmd,
            project_root,
            &env,
            isolate_process_group,
            spawn_hook.clone(),
            hook_timeout,
            effective_no_output_timeout,
        );
        clear_guard_child(&lock_guard);
        if let Some(cancelled) = check_cancelled(&lock_guard, &step.name, step_start) {
            return Ok(cancelled);
        }
        take_spawn_error(&spawn_error, &step.name)?;
        if let Some(terminated) = hook_termination_result(
            hook_result?,
            &step.name,
            &hook_cmd,
            step_start,
            effective_timeout,
        ) {
            return Ok(terminated);
        }
    }

    if let Some(cancelled) = check_cancelled(&lock_guard, &step.name, step_start) {
        return Ok(cancelled);
    }

    let command_timeout = if step.hooks.before.is_empty() {
        effective_timeout
    } else {
        let Some(remaining) = remaining_step_timeout(effective_timeout, step_start) else {
            let reason = TerminationReason::Timeout(effective_timeout.unwrap_or(Duration::ZERO));
            return Ok(StepResult::failure(
                &step.name,
                step_start.elapsed(),
                format!("Command {}", reason.description()),
                None,
            )
            .with_termination_reason(reason));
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
        isolate_process_group,
        on_spawn: spawn_hook.clone(),
    };

    let cmd_result = if let Some(callback) = output_callback {
        execute_streaming(&command, &cmd_options, callback)
    } else {
        execute(&command, &cmd_options)
    };
    clear_guard_child(&lock_guard);

    if let Some(cancelled) = check_cancelled(&lock_guard, &step.name, step_start) {
        return Ok(cancelled);
    }
    take_spawn_error(&spawn_error, &step.name)?;

    let result = cmd_result?;

    if let Some(raw_reason) = result.termination_reason {
        let reason = match (raw_reason, effective_timeout) {
            (TerminationReason::Timeout(_), Some(configured)) => {
                TerminationReason::Timeout(configured)
            }
            _ => raw_reason,
        };
        let captured_stderr = (!result.stderr.is_empty()).then_some(result.stderr);
        return Ok(StepResult::failure(
            &step.name,
            step_start.elapsed(),
            format!("Command {}", reason.description()),
            captured_stderr,
        )
        .with_termination_reason(reason));
    }

    if !result.success {
        return Ok(StepResult::failure(
            &step.name,
            result.duration,
            format!("Command failed with exit code {:?}", result.exit_code),
            Some(result.stderr),
        ));
    }

    for hook in &step.hooks.after {
        if let Some(cancelled) = check_cancelled(&lock_guard, &step.name, step_start) {
            return Ok(cancelled);
        }
        let Some(hook_timeout) = remaining_step_timeout(effective_timeout, step_start) else {
            let reason = TerminationReason::Timeout(effective_timeout.unwrap_or(Duration::ZERO));
            return Ok(StepResult::failure(
                &step.name,
                step_start.elapsed(),
                format!("Command {}", reason.description()),
                None,
            )
            .with_termination_reason(reason));
        };
        let hook_cmd = resolve_string(hook, context)?;
        let hook_result = execute_hook(
            &hook_cmd,
            project_root,
            &env,
            isolate_process_group,
            spawn_hook.clone(),
            hook_timeout,
            effective_no_output_timeout,
        );
        clear_guard_child(&lock_guard);
        if let Some(cancelled) = check_cancelled(&lock_guard, &step.name, step_start) {
            return Ok(cancelled);
        }
        take_spawn_error(&spawn_error, &step.name)?;
        if let Some(terminated) = hook_termination_result(
            hook_result?,
            &step.name,
            &hook_cmd,
            step_start,
            effective_timeout,
        ) {
            return Ok(terminated);
        }
    }

    if let Some(cancelled) = check_cancelled(&lock_guard, &step.name, step_start) {
        return Ok(cancelled);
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
    ))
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

fn check_cancelled(
    guard: &Option<Arc<Mutex<RunLockGuard>>>,
    step_name: &str,
    step_start: Instant,
) -> Option<StepResult> {
    let g = guard.as_ref()?;
    let mut locked = match g.lock() {
        Ok(locked) => locked,
        Err(err) => {
            tracing::warn!(
                "Run lock guard mutex poisoned while checking cancellation for step '{step_name}': {err}"
            );
            return None;
        }
    };
    if locked.is_cancelled() {
        let signal_guard = locked.take_signal_guard();
        Some(
            StepResult::cancelled(
                step_name,
                step_start.elapsed(),
                Some("Cancelled".to_string()),
                Some(locked.lock_id().to_string()),
            )
            .with_cancel_signal_guard(signal_guard),
        )
    } else {
        None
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

fn hook_termination_result(
    termination: Option<(TerminationReason, String)>,
    step_name: &str,
    hook_cmd: &str,
    step_start: Instant,
    effective_timeout: Option<Duration>,
) -> Option<StepResult> {
    let (raw_reason, stderr) = termination?;
    let reason = match (raw_reason, effective_timeout) {
        (TerminationReason::Timeout(_), Some(configured)) => TerminationReason::Timeout(configured),
        _ => raw_reason,
    };
    let output = (!stderr.is_empty()).then_some(stderr);
    Some(
        StepResult::failure(
            step_name,
            step_start.elapsed(),
            format!("Hook '{}' {}", hook_cmd, reason.description()),
            output,
        )
        .with_termination_reason(reason),
    )
}

fn execute_hook(
    command: &str,
    cwd: &Path,
    env: &HashMap<String, String>,
    isolate_process_group: bool,
    on_spawn: Option<SpawnHook>,
    timeout: Option<Duration>,
    no_output_timeout: Option<Duration>,
) -> Result<Option<(TerminationReason, String)>> {
    let options = CommandOptions {
        cwd: Some(cwd.to_path_buf()),
        env: env.clone(),
        capture_stdout: true,
        capture_stderr: true,
        stdin_null: true,
        timeout,
        no_output_timeout,
        isolate_process_group,
        on_spawn,
    };

    let result = execute(command, &options)?;

    if let Some(reason) = result.termination_reason {
        return Ok(Some((reason, result.stderr)));
    }

    if !result.success {
        return Err(BivvyError::StepExecutionError {
            step: "hook".to_string(),
            message: format!("Hook '{}' failed: {}", command, result.stderr),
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

    // Note: Tests for check-based skipping and force behavior
    // have been removed from the executor because check evaluation is now
    // handled by the orchestrator (Phase 5 of the system redesign).
    // See orchestrate.rs and workflow.rs tests for check evaluation coverage.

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

        let mut step = make_step("echo $DATABASE_URL");
        step.env_vars
            .env
            .insert("DATABASE_URL".to_string(), "from_step".to_string());

        let mut process_env = HashMap::new();
        process_env.insert("DATABASE_URL".to_string(), "from_shell".to_string());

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

        // Actually-ran results are not "check passed"
        assert!(
            !StepResult::success("a", Duration::from_secs(1), Some(0), None).was_check_passed()
        );
        assert!(
            !StepResult::failure("a", Duration::from_secs(1), "boom".into(), None)
                .was_check_passed()
        );
        // User-skipped results are not "check passed"
        assert!(!StepResult::skipped("a", check_result).was_check_passed());
    }

    #[test]
    fn actually_executed_only_for_real_runs() {
        let check_result = crate::checks::CheckResult::passed("done");

        // Real executions count
        assert!(
            StepResult::success("a", Duration::from_secs(1), Some(0), None).actually_executed()
        );
        assert!(
            StepResult::failure("a", Duration::from_secs(1), "boom".into(), None)
                .actually_executed()
        );

        // Non-runs do not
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

    // Note: Precondition tests have been removed from the executor because
    // precondition evaluation is now handled by the orchestrator (Phase 5).
    // See orchestrate.rs and workflow.rs tests for precondition coverage.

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
}
