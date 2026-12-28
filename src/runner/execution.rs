//! Step execution with retry and interactive recovery.
//!
//! Extracted from `orchestrate.rs` to reduce its size. Contains the
//! execution lifecycle: spinner display, output capture, auto-retries,
//! and the interactive recovery menu.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use tracing::warn;

use crate::config::interpolation::InterpolationContext;
use crate::config::SlotWeight;
use crate::error::Result;
use crate::logging::{BivvyEvent, EventBus};
use crate::runner::run_slots::{RunSlotsPolicy, SlotWaitEvent, WaitStatusCallback};
use crate::secrets::OutputMasker;
use crate::shell::OutputCallback;
use crate::steps::executor::build_step_env_lenient;
use crate::steps::{
    execute_step, ExecutionOptions, ResolvedStep, RunRecorder, StepResult, StepStatus,
};
use crate::ui::{format_duration, OutputMode, Prompt, PromptOption, PromptType, UserInterface};

use super::diagnostic;
use super::display::StepDisplay;
use super::json_report::build_step_secret_masker;
use super::patterns::{self, FixSuggestion, StepContext};
use super::recovery::{self, RecoveryAction};
use super::result_reuse::ResultSession;

/// Maximum total execution attempts per step (auto-retries + manual retries).
/// Prevents infinite loops when the recovery prompt always returns "retry"
/// (e.g., in test environments with MockUI).
pub(super) const MAX_STEP_ATTEMPTS: u32 = 100;

/// Diagnostic analysis produced after a step fails.
pub(super) struct FailureAnalysis {
    /// The error and output, with secret values masked.
    pub combined_output: String,
    /// The fix that fits best. Its label and command can hold secret values.
    pub fix: Option<FixSuggestion>,
    /// What to try, with secret values masked.
    pub hint: Option<String>,
    /// Possible fixes. Their labels and commands can hold secret values.
    pub resolutions: Vec<diagnostic::ResolutionCandidate>,
    /// Masks the step's secret values in what is shown or logged.
    pub masker: OutputMasker,
}

/// Return what masks the secret values a step runs with.
pub(super) fn step_masker(
    step: &ResolvedStep,
    project_root: &Path,
    context: &InterpolationContext,
    base_env: &HashMap<String, String>,
    process_env: &HashMap<String, String>,
    secret_patterns: &[String],
) -> OutputMasker {
    let env = build_step_env_lenient(step, project_root, base_env, process_env);
    let context = context.with_step_inputs(&step.inputs);
    build_step_secret_masker(&env, &context, secret_patterns)
}

/// Analyze a failed step result through the diagnostic funnel or pattern matcher.
pub(super) fn analyze_step_failure(
    result: &StepResult,
    diagnostic_funnel: bool,
    step_ctx: &StepContext<'_>,
    workflow_state: &diagnostic::WorkflowState<'_>,
    masker: OutputMasker,
) -> FailureAnalysis {
    let trimmed_output = result
        .unmasked_output
        .as_ref()
        .map(|output| output.0.as_str())
        .or(result.output.as_deref())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let combined_output = match (result.termination_reason, trimmed_output) {
        (Some(_), Some(out)) => {
            let reason = result.error.as_deref().unwrap_or("Command failed");
            format!("{reason}\n{out}")
        }
        (_, Some(out)) => out.to_string(),
        (_, None) => result
            .error
            .as_deref()
            .unwrap_or("Command failed")
            .to_string(),
    };

    let (fix, hint, resolutions) = if diagnostic_funnel {
        let diag_ctx = diagnostic::StepContext {
            name: step_ctx.name,
            command: step_ctx.command,
            requires: step_ctx.requires,
            template: step_ctx.template,
        };
        let diag = diagnostic::diagnose(&combined_output, &diag_ctx, workflow_state);
        let hints: Vec<String> = diag
            .resolutions
            .iter()
            .filter(|r| r.confidence >= 0.1 && r.confidence < 0.3)
            .map(|r| r.label.clone())
            .collect();
        let hint = if hints.is_empty() {
            None
        } else {
            Some(format!("You might try: {}", hints.join(", or ")))
        };
        (None, hint, diag.resolutions)
    } else {
        let fix = patterns::find_fix(&combined_output, step_ctx);
        let hint = patterns::find_hint(&combined_output, step_ctx);
        (fix, hint, Vec::new())
    };

    FailureAnalysis {
        combined_output: masker.mask(&combined_output),
        fix,
        hint: hint.map(|hint| masker.mask(&hint)),
        resolutions,
        masker,
    }
}

/// Result of executing a step with the retry/recovery loop.
pub(super) struct StepExecutionResult {
    /// The final step result.
    pub result: StepResult,
    /// Whether the user chose to skip in the recovery menu.
    pub skipped_by_user: bool,
    /// Whether the user chose to abort in the recovery menu.
    pub aborted: bool,
    /// Whether the step was cancelled while running.
    pub cancelled: bool,
}

/// Identity and display layout for the step being executed.
pub(super) struct StepIdentity<'a> {
    pub step: &'a ResolvedStep,
    pub name: &'a str,
    pub number: &'a str,
    pub indent: usize,
}

/// Environment and interpolation context for step execution.
pub(super) struct StepRunEnv<'a> {
    pub project_root: &'a Path,
    pub workflow_name: Option<&'a str>,
    pub log_path: Option<&'a Path>,
    pub context: &'a InterpolationContext,
    pub base_env: &'a HashMap<String, String>,
    pub process_env: &'a HashMap<String, String>,
    pub results: &'a ResultSession<'a>,
}

/// Flags controlling step execution behavior.
pub(super) struct StepRunFlags<'a> {
    pub needs_force: bool,
    pub dry_run: bool,
    pub interactive: bool,
    pub diagnostic_funnel: bool,
    pub run_lock_override: Option<bool>,
    pub timeout_override: Option<Option<Duration>>,
    pub no_output_timeout_override: Option<Option<Duration>>,
    pub after_always: bool,
    pub secret_patterns: Vec<String>,
    pub run_slots: Option<RunSlotsPolicy>,
    pub slot_weight_override: Option<SlotWeight>,
    pub recorder: Option<Arc<dyn RunRecorder + 'a>>,
}

/// Mutable UI channels available to the step execution lifecycle.
pub(super) struct StepRunUi<'a> {
    pub ui: &'a mut dyn UserInterface,
    pub step_display: &'a mut dyn StepDisplay,
    pub event_bus: &'a mut EventBus,
}

/// Diagnostic helpers passed through to error analysis and the recovery menu.
pub(super) struct StepRunDiagnostics<'a> {
    pub step_ctx: &'a StepContext<'a>,
    pub workflow_state: &'a diagnostic::WorkflowState<'a>,
}

/// Execute a step with retry and interactive recovery.
///
/// This handles the full execution lifecycle: spinner display, output capture,
/// auto-retries, and the interactive recovery menu (retry/fix/shell/skip/abort).
pub(super) fn execute_step_with_recovery(
    identity: &StepIdentity<'_>,
    env: &StepRunEnv<'_>,
    flags: &StepRunFlags<'_>,
    diagnostics: &StepRunDiagnostics<'_>,
    run_ui: StepRunUi<'_>,
) -> Result<StepExecutionResult> {
    let step = identity.step;
    let step_name = identity.name;
    let step_number = identity.number;
    let step_indent = identity.indent;
    let project_root = env.project_root;
    let context = env.context;
    let base_env = env.base_env;
    let process_env = env.process_env;
    let needs_force = flags.needs_force;
    let dry_run = flags.dry_run;
    let interactive = flags.interactive;
    let diagnostic_funnel = flags.diagnostic_funnel;
    let step_ctx = diagnostics.step_ctx;
    let workflow_state = diagnostics.workflow_state;
    let StepRunUi {
        ui,
        step_display,
        event_bus,
    } = run_ui;
    let mut retry_count: u32 = 0;
    let mut fix_history: HashSet<String> = HashSet::new();
    let mut skipped_by_user = false;
    let mut aborted = false;
    let mut cancelled = false;
    let mut final_result: Option<StepResult> = None;

    'step_execution: loop {
        let display_command = if step.behavior.sensitive {
            "[SENSITIVE]".to_string()
        } else {
            step.execution.command.clone()
        };
        let may_wait = !dry_run && flags.run_slots.is_some();
        step_display.begin_execution(&display_command, may_wait);
        let output_mode = step_display.output_mode();
        let output_callback: Option<OutputCallback> = step_display.live_output_callback();
        let display_wait_cb = may_wait
            .then(|| step_display.wait_status_callback())
            .flatten();

        let _ = step_number;

        let step_start = Instant::now();
        let exec_outcome = if may_wait {
            enum SeqWorkerMessage {
                Waiting { reason: String, detail: String },
                Done(Box<Result<StepResult>>),
            }

            let (tx, rx) = mpsc::channel::<SeqWorkerMessage>();
            let wait_tx = tx.clone();
            let wait_callback: WaitStatusCallback = Arc::new(move |event| {
                if let SlotWaitEvent::Waiting(status) = event {
                    let _ = wait_tx.send(SeqWorkerMessage::Waiting {
                        reason: status.reason.category().to_string(),
                        detail: status.message(),
                    });
                }
                if let Some(ref cb) = display_wait_cb {
                    cb(event);
                }
            });
            let exec_options = ExecutionOptions {
                force: needs_force,
                dry_run,
                capture_output: output_callback.is_none(),
                secret_patterns: flags.secret_patterns.clone(),
                run_lock_workflow: super::workflow::run_lock_workflow_name(env.workflow_name),
                run_lock_log_path: env.log_path.map(Path::to_path_buf),
                run_lock_override: flags.run_lock_override,
                timeout_override: flags.timeout_override,
                no_output_timeout_override: flags.no_output_timeout_override,
                after_always: Some(flags.after_always),
                run_slots: flags.run_slots.clone(),
                slot_weight_override: flags.slot_weight_override,
                wait_callback: Some(wait_callback),
                recorder: flags.recorder.clone(),
                check_search_path: env.results.check_search_path(step),
            };
            let mut outcome: Option<Result<StepResult>> = None;
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    let res = execute_step(
                        step,
                        project_root,
                        context,
                        base_env,
                        process_env,
                        &exec_options,
                        output_callback,
                    );
                    let _ = tx.send(SeqWorkerMessage::Done(Box::new(res)));
                });
                while let Ok(msg) = rx.recv() {
                    match msg {
                        SeqWorkerMessage::Waiting { reason, detail } => {
                            event_bus.emit(&BivvyEvent::StepWaiting {
                                name: step_name.to_string(),
                                reason,
                                detail,
                            });
                        }
                        SeqWorkerMessage::Done(res) => {
                            outcome = Some(*res);
                            break;
                        }
                    }
                }
            });
            outcome.unwrap_or_else(|| {
                Err(crate::error::BivvyError::StepExecutionError {
                    step: step_name.to_string(),
                    message: format!("Step '{step_name}' worker exited unexpectedly"),
                })
            })
        } else {
            let exec_options = ExecutionOptions {
                force: needs_force,
                dry_run,
                capture_output: output_callback.is_none(),
                secret_patterns: flags.secret_patterns.clone(),
                run_lock_workflow: super::workflow::run_lock_workflow_name(env.workflow_name),
                run_lock_log_path: env.log_path.map(Path::to_path_buf),
                run_lock_override: flags.run_lock_override,
                timeout_override: flags.timeout_override,
                no_output_timeout_override: flags.no_output_timeout_override,
                after_always: Some(flags.after_always),
                run_slots: None,
                slot_weight_override: flags.slot_weight_override,
                wait_callback: None,
                recorder: flags.recorder.clone(),
                check_search_path: env.results.check_search_path(step),
            };
            execute_step(
                step,
                project_root,
                context,
                base_env,
                process_env,
                &exec_options,
                output_callback,
            )
        };
        let result = match exec_outcome {
            Ok(result) => result,
            Err(e @ crate::error::BivvyError::RunLocked { .. })
            | Err(e @ crate::error::BivvyError::SlotUnavailable { .. })
            | Err(e @ crate::error::BivvyError::RequiredStepsUnmet(_)) => {
                step_display.finish_and_clear();
                return Err(e);
            }
            Err(e) => {
                let masker = step_masker(
                    step,
                    project_root,
                    context,
                    base_env,
                    process_env,
                    &flags.secret_patterns,
                );
                let safe_error = crate::steps::executor::sanitize_step_error(
                    &e,
                    step.behavior.sensitive,
                    &masker,
                );
                warn!("Step '{}' errored: {}", step_name, safe_error);
                StepResult::failure(step_name, step_start.elapsed(), safe_error, None)
            }
        };

        if let Some(ref output) = result.output {
            for line in output.lines() {
                event_bus.emit(&BivvyEvent::StepOutput {
                    name: step_name.to_string(),
                    stream: "stdout".to_string(),
                    line: line.to_string(),
                });
            }
        }

        let duration_str = format_duration(result.duration);

        match result.status() {
            StepStatus::Completed => {
                let detail = if retry_count > 0 {
                    Some(format!("succeeded on retry (attempt {})", retry_count + 1))
                } else {
                    None
                };
                step_display.finish(
                    StepStatus::Completed,
                    Some(result.duration),
                    detail.as_deref(),
                );
                report_after_hook_errors(
                    step_name,
                    &result.after_hook_errors,
                    step_indent,
                    step_display,
                    event_bus,
                );
                let mut r = result;
                r.recovery_detail = detail;
                final_result = Some(r);
                break 'step_execution;
            }
            StepStatus::Skipped => {
                step_display.finish(StepStatus::Skipped, None, None);
                final_result = Some(result);
                break 'step_execution;
            }
            StepStatus::Cancelled => {
                step_display.finish(StepStatus::Cancelled, Some(result.duration), None);
                report_after_hook_errors(
                    step_name,
                    &result.after_hook_errors,
                    step_indent,
                    step_display,
                    event_bus,
                );
                cancelled = true;
                final_result = Some(result);
                break 'step_execution;
            }
            StepStatus::Failed => {
                env.results
                    .progress()
                    .keep_failed_attempt(&result, retry_count + 1);
                let termination_detail = result.termination_reason.map(|r| r.description());
                step_display.finish(
                    StepStatus::Failed,
                    Some(result.duration),
                    termination_detail.as_deref(),
                );
                let _ = duration_str;

                let FailureAnalysis {
                    combined_output,
                    fix,
                    hint,
                    resolutions,
                    masker,
                } = analyze_step_failure(
                    &result,
                    diagnostic_funnel,
                    step_ctx,
                    workflow_state,
                    step_masker(
                        step,
                        project_root,
                        context,
                        base_env,
                        process_env,
                        &flags.secret_patterns,
                    ),
                );

                let output_was_streamed =
                    !step_display.is_interactive() && output_mode == OutputMode::Verbose;
                if !output_was_streamed {
                    step_display.show_error_block(
                        &masker.mask(&step.execution.command),
                        &combined_output,
                        hint.as_deref(),
                        step_indent,
                    );
                }

                report_after_hook_errors(
                    step_name,
                    &result.after_hook_errors,
                    step_indent,
                    step_display,
                    event_bus,
                );

                if step.behavior.allow_failure {
                    final_result = Some(result);
                    break 'step_execution;
                }

                if retry_count < step.execution.retry {
                    retry_count += 1;
                    step_display.message(&format!(
                        "{}Retrying... (attempt {}/{})",
                        " ".repeat(step_indent),
                        retry_count + 1,
                        step.execution.retry + 1
                    ));
                    continue 'step_execution;
                }

                if !interactive {
                    final_result = Some(result);
                    break 'step_execution;
                }

                if retry_count >= MAX_STEP_ATTEMPTS {
                    warn!(
                        "Step '{}' exceeded max recovery attempts ({})",
                        step_name, MAX_STEP_ATTEMPTS
                    );
                    final_result = Some(result);
                    break 'step_execution;
                }

                let failure = FailureContext {
                    result,
                    combined_output: &combined_output,
                    fix,
                    hint,
                    resolutions: &resolutions,
                    masker: &masker,
                    diagnostic_funnel,
                };
                let mut outcome = RecoveryOutcome {
                    fix_history: &mut fix_history,
                    retry_count: &mut retry_count,
                    skipped_by_user: &mut skipped_by_user,
                    aborted: &mut aborted,
                    final_result: &mut final_result,
                };
                let answered = handle_recovery_menu(
                    RecoveryStep {
                        step,
                        name: step_name,
                        indent: step_indent,
                    },
                    failure,
                    &mut outcome,
                    RecoveryEnv {
                        project_root,
                        base_env,
                        process_env,
                    },
                    StepRunUi {
                        ui,
                        step_display,
                        event_bus,
                    },
                );
                env.results.files_may_have_changed();
                answered?;
                if final_result.is_some() {
                    break 'step_execution;
                }
                continue 'step_execution;
            }
            _ => {
                final_result = Some(result);
                break 'step_execution;
            }
        }
    }

    let mut final_result = final_result.expect("step execution loop must produce a result");
    if !dry_run {
        final_result.attempts = retry_count + 1;
    }

    Ok(StepExecutionResult {
        result: final_result,
        skipped_by_user,
        aborted,
        cancelled,
    })
}

pub(super) fn report_after_hook_errors(
    step_name: &str,
    errors: &[String],
    step_indent: usize,
    step_display: &mut dyn StepDisplay,
    event_bus: &mut EventBus,
) {
    let pad = " ".repeat(step_indent);
    for hook_err in errors {
        warn!("After hook failed for step '{}': {}", step_name, hook_err);
        step_display.error(&format!("{}After hook failed: {}", pad, hook_err));
        event_bus.emit(&BivvyEvent::StepOutput {
            name: step_name.to_string(),
            stream: "stderr".to_string(),
            line: format!("After hook failed: {}", hook_err),
        });
    }
}

/// Immutable description of a step failure, fed to the recovery menu.
pub(super) struct FailureContext<'a> {
    /// The failing step result; consumed if the user skips/aborts.
    pub result: StepResult,
    pub combined_output: &'a str,
    pub fix: Option<FixSuggestion>,
    pub hint: Option<String>,
    pub resolutions: &'a [diagnostic::ResolutionCandidate],
    pub masker: &'a OutputMasker,
    pub diagnostic_funnel: bool,
}

/// Mutable recovery state that the menu updates on the way out.
pub(super) struct RecoveryOutcome<'a> {
    pub fix_history: &'a mut HashSet<String>,
    pub retry_count: &'a mut u32,
    pub skipped_by_user: &'a mut bool,
    pub aborted: &'a mut bool,
    pub final_result: &'a mut Option<StepResult>,
}

/// Minimal step identity needed by the recovery menu (no `step_number` here).
pub(super) struct RecoveryStep<'a> {
    pub step: &'a ResolvedStep,
    pub name: &'a str,
    pub indent: usize,
}

/// Environment paths/env-vars required to run fix commands and debug shells.
pub(super) struct RecoveryEnv<'a> {
    pub project_root: &'a Path,
    pub base_env: &'a HashMap<String, String>,
    pub process_env: &'a HashMap<String, String>,
}

/// Handle the interactive recovery menu after a step failure.
///
/// Sets `final_result` (via `outcome`) if the user chose to skip or abort.
/// Returns `Ok(())` to let the caller decide whether to continue or break
/// the execution loop.
pub(super) fn handle_recovery_menu(
    target: RecoveryStep<'_>,
    failure: FailureContext<'_>,
    outcome: &mut RecoveryOutcome<'_>,
    env: RecoveryEnv<'_>,
    run_ui: StepRunUi<'_>,
) -> Result<()> {
    let RecoveryStep {
        step,
        name: step_name,
        indent: step_indent,
    } = target;
    let RecoveryEnv {
        project_root,
        base_env,
        process_env,
    } = env;
    let FailureContext {
        result,
        combined_output,
        fix,
        hint,
        resolutions,
        masker,
        diagnostic_funnel,
    } = failure;
    let StepRunUi {
        ui,
        step_display,
        event_bus,
    } = run_ui;

    let pad = " ".repeat(step_indent);
    event_bus.emit(&BivvyEvent::RecoveryStarted {
        step: step_name.to_string(),
        error: combined_output.to_string(),
    });
    let has_hint = hint.is_some();
    loop {
        let action = if diagnostic_funnel {
            recovery::prompt_recovery_multi(
                ui,
                step_name,
                resolutions,
                outcome.fix_history,
                masker,
                step_indent,
            )?
        } else {
            recovery::prompt_recovery(
                ui,
                step_name,
                fix.as_ref(),
                has_hint,
                outcome.fix_history,
                masker,
                step_indent,
            )?
        };

        match action {
            RecoveryAction::Retry => {
                event_bus.emit(&BivvyEvent::RecoveryActionTaken {
                    step: step_name.to_string(),
                    action: "retry".to_string(),
                    command: None,
                });
                *outcome.retry_count += 1;
                return Ok(());
            }
            RecoveryAction::Fix(ref cmd) | RecoveryAction::CustomFix(ref cmd) => {
                let is_custom = matches!(action, RecoveryAction::CustomFix(_));
                let cmd = cmd.clone();
                let shown_cmd = masker.mask(&cmd);
                if recovery::confirm_fix(ui, step_name, &shown_cmd)? {
                    event_bus.emit(&BivvyEvent::RecoveryActionTaken {
                        step: step_name.to_string(),
                        action: if is_custom {
                            "custom_fix".to_string()
                        } else {
                            "fix".to_string()
                        },
                        command: Some(shown_cmd),
                    });
                    let fix_env = build_step_env_lenient(step, project_root, base_env, process_env);
                    let fix_ok = recovery::run_fix(&cmd, project_root, &fix_env)?;
                    outcome.fix_history.insert(cmd.clone());
                    if fix_ok {
                        step_display.message(&format!("{}Fix command succeeded.", pad));
                    } else {
                        step_display.message(&format!("{}Fix command failed.", pad));
                    }
                    *outcome.retry_count += 1;
                    return Ok(());
                }
            }
            RecoveryAction::Shell => {
                event_bus.emit(&BivvyEvent::RecoveryActionTaken {
                    step: step_name.to_string(),
                    action: "shell".to_string(),
                    command: None,
                });
                step_display.message(&format!(
                    "{}Dropping to debug shell (exit to return)...",
                    pad
                ));
                let debug_env =
                    crate::steps::build_step_env(step, project_root, base_env, process_env)?;
                crate::shell::debug::spawn_debug_shell(step_name, project_root, &debug_env)?;
            }
            RecoveryAction::Skip => {
                event_bus.emit(&BivvyEvent::RecoveryActionTaken {
                    step: step_name.to_string(),
                    action: "skip".to_string(),
                    command: None,
                });
                *outcome.skipped_by_user = true;
                let mut r = result;
                r.recovery_detail = Some("skipped by user after failure".to_string());
                *outcome.final_result = Some(r);
                return Ok(());
            }
            RecoveryAction::Abort => {
                event_bus.emit(&BivvyEvent::RecoveryActionTaken {
                    step: step_name.to_string(),
                    action: "abort".to_string(),
                    command: None,
                });
                *outcome.aborted = true;
                let mut r = result;
                r.recovery_detail = Some("aborted by user".to_string());
                *outcome.final_result = Some(r);
                return Ok(());
            }
        }
    }
}

/// Return the answer to use for a prompt when nobody can be asked.
pub(super) fn default_answer(config: &crate::config::schema::PromptConfig) -> Option<String> {
    config.default.as_ref().map(|default| match default {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Bool(b) => b.to_string(),
        serde_yaml::Value::Number(n) => n.to_string(),
        _ => format!("{:?}", default),
    })
}

/// Convert a config-level PromptConfig into a UI Prompt.
pub(super) fn config_prompt_to_ui_prompt(config: &crate::config::schema::PromptConfig) -> Prompt {
    use crate::config::schema::PromptType as ConfigPromptType;

    let default = config.default.as_ref().and_then(|v| match v {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Bool(b) => Some(b.to_string()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        _ => None,
    });

    let prompt_type = match &config.prompt_type {
        ConfigPromptType::Select => PromptType::Select {
            options: config
                .options
                .iter()
                .map(|o| PromptOption {
                    label: o.label.clone(),
                    value: o.value.clone(),
                })
                .collect(),
        },
        ConfigPromptType::Multiselect => PromptType::MultiSelect {
            options: config
                .options
                .iter()
                .map(|o| PromptOption {
                    label: o.label.clone(),
                    value: o.value.clone(),
                })
                .collect(),
        },
        ConfigPromptType::Confirm => PromptType::Confirm,
        ConfigPromptType::Input => PromptType::Input,
    };

    Prompt {
        key: config.key.clone(),
        question: config.question.clone(),
        prompt_type,
        default,
    }
}
