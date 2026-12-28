//! Stable process exit code constants and mapping functions.
//!
//! Centralizes the contract between [`BivvyError`] / [`WorkflowResult`] and
//! process exit codes so callers and scripts can distinguish step failure from
//! blocked steps, configuration errors, template errors, and interruptions.

use crate::error::BivvyError;
use crate::runner::WorkflowResult;

/// Command completed successfully.
pub const EXIT_SUCCESS: i32 = 0;

/// One or more steps failed during execution.
pub const EXIT_STEP_FAILURE: i32 = 1;

/// Configuration was missing, invalid, or failed validation.
pub const EXIT_CONFIG_ERROR: i32 = 2;

/// Project or environment detection failed.
pub const EXIT_DETECTION_ERROR: i32 = 3;

/// Template resolution or materialization failed.
pub const EXIT_TEMPLATE_ERROR: i32 = 5;

/// One or more steps were blocked and could not run (distinct from step failure).
pub const EXIT_STEP_BLOCKED: i32 = 6;

/// Unexpected internal error.
pub const EXIT_INTERNAL_ERROR: i32 = 10;

/// Run was interrupted by signal (`SIGINT`) or cancelled via `bivvy cancel`.
pub const EXIT_INTERRUPTED: i32 = 130;

/// Map a [`BivvyError`] to its stable process exit code.
#[deny(unreachable_patterns)]
pub fn exit_code_for_error(error: &BivvyError) -> i32 {
    match error {
        BivvyError::ConfigNotFound { .. }
        | BivvyError::ConfigParseError { .. }
        | BivvyError::ConfigValidationError { .. }
        | BivvyError::CircularDependency { .. }
        | BivvyError::UntrustedUrl { .. }
        | BivvyError::UntrustedUrlDeclined { .. }
        | BivvyError::RefusedExtendsUrl { .. }
        | BivvyError::RefusedAddress(_)
        | BivvyError::RefusedTemplateSource(_)
        | BivvyError::InvalidTemplateSourceUrl { .. }
        | BivvyError::InvalidAnswer { .. } => EXIT_CONFIG_ERROR,
        BivvyError::UnknownTemplate { .. } => EXIT_TEMPLATE_ERROR,
        BivvyError::RunLocked { .. }
        | BivvyError::SlotUnavailable { .. }
        | BivvyError::RequiredStepsUnmet(_) => EXIT_STEP_BLOCKED,
        BivvyError::StepExecutionError { .. }
        | BivvyError::CommandFailed { .. }
        | BivvyError::RequirementMissing { .. }
        | BivvyError::RequirementCheckFailed { .. }
        | BivvyError::ShellError { .. } => EXIT_STEP_FAILURE,
        BivvyError::StepResultsNotSaved { .. }
        | BivvyError::BaselinesNotRemoved { .. }
        | BivvyError::Io(_)
        | BivvyError::Other(_) => EXIT_INTERNAL_ERROR,
    }
}

/// Map a [`BivvyError`] to the `kind` string used in structured JSON error output.
#[deny(unreachable_patterns)]
pub fn error_kind_for_error(error: &BivvyError) -> &'static str {
    match error {
        BivvyError::ConfigNotFound { .. }
        | BivvyError::ConfigParseError { .. }
        | BivvyError::ConfigValidationError { .. }
        | BivvyError::CircularDependency { .. }
        | BivvyError::UntrustedUrl { .. }
        | BivvyError::UntrustedUrlDeclined { .. }
        | BivvyError::RefusedExtendsUrl { .. }
        | BivvyError::RefusedAddress(_)
        | BivvyError::RefusedTemplateSource(_)
        | BivvyError::InvalidTemplateSourceUrl { .. }
        | BivvyError::InvalidAnswer { .. } => "config",
        BivvyError::UnknownTemplate { .. } => "template",
        BivvyError::RunLocked { .. }
        | BivvyError::SlotUnavailable { .. }
        | BivvyError::RequiredStepsUnmet(_) => "blocked",
        BivvyError::StepExecutionError { .. }
        | BivvyError::CommandFailed { .. }
        | BivvyError::RequirementMissing { .. }
        | BivvyError::RequirementCheckFailed { .. }
        | BivvyError::ShellError { .. } => "engine",
        BivvyError::StepResultsNotSaved { .. }
        | BivvyError::BaselinesNotRemoved { .. }
        | BivvyError::Io(_)
        | BivvyError::Other(_) => "internal",
    }
}

/// Map a completed [`WorkflowResult`] to its stable process exit code.
///
/// Precedence:
/// 1. Cancelled or interrupted -> [`EXIT_INTERRUPTED`] (`130`)
/// 2. Aborted by user -> [`EXIT_STEP_FAILURE`] (`1`)
/// 3. Succeeded -> [`EXIT_SUCCESS`] (`0`)
/// 4. Any step executed and failed -> [`EXIT_STEP_FAILURE`] (`1`)
/// 5. Any step was blocked (and none failed) -> [`EXIT_STEP_BLOCKED`] (`6`)
/// 6. Fallback -> [`EXIT_STEP_FAILURE`] (`1`)
pub fn exit_code_for_workflow(result: &WorkflowResult) -> i32 {
    if result.cancelled {
        EXIT_INTERRUPTED
    } else if result.aborted {
        EXIT_STEP_FAILURE
    } else if result.success {
        EXIT_SUCCESS
    } else if result.has_failed_steps() {
        EXIT_STEP_FAILURE
    } else if result.has_blocked_steps() {
        EXIT_STEP_BLOCKED
    } else {
        EXIT_STEP_FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::json_report::{
        BlockReasonKind, PlannedAction, StepJsonStatus, StepRunDecision, StepRunReport,
    };
    use crate::steps::StepResult;
    use std::path::PathBuf;
    use std::time::Duration;

    fn base_result() -> WorkflowResult {
        WorkflowResult {
            workflow: "default".to_string(),
            steps: Vec::new(),
            skipped: Vec::new(),
            duration: Duration::from_millis(10),
            success: true,
            aborted: false,
            cancelled: false,
            cancel_lock_ids: Vec::new(),
            step_reports: Vec::new(),
            has_blocked_steps: false,
        }
    }

    fn blocked_report(name: &str, reason: BlockReasonKind) -> StepRunReport {
        StepRunReport {
            name: name.to_string(),
            title: name.to_string(),
            status: StepJsonStatus::Blocked,
            decision: StepRunDecision::Blocked,
            ran: false,
            decision_reason: Some("Blocked".to_string()),
            planned_action: PlannedAction::Block,
            skip_reason: None,
            block_reason: Some(reason),
            started_at: None,
            duration_ms: 0,
            exit_code: None,
            attempts: 0,
            command: "git status".to_string(),
            timeout: None,
            depends_on: Vec::new(),
            output: None,
        }
    }

    #[test]
    fn config_errors_map_to_exit_2() {
        let cases = [
            BivvyError::ConfigNotFound {
                path: PathBuf::from(".bivvy/config.yml"),
            },
            BivvyError::ConfigParseError {
                path: PathBuf::from(".bivvy/config.yml"),
                message: "bad yaml".to_string(),
            },
            BivvyError::ConfigValidationError {
                message: "invalid".to_string(),
            },
            BivvyError::CircularDependency {
                cycle: "a -> b -> a".to_string(),
            },
            BivvyError::UntrustedUrl {
                kind: "config".to_string(),
                url: "https://example.invalid/config.yml".to_string(),
            },
            BivvyError::UntrustedUrlDeclined {
                kind: "template source".to_string(),
                url: "https://example.invalid/templates.yml".to_string(),
            },
            BivvyError::RefusedExtendsUrl {
                message: "Extends URL must not reference cloud metadata addresses: http://169.254.169.254/".to_string(),
            },
            BivvyError::RefusedAddress(
                crate::config::RedirectRefusal::CloudMetadata {
                    from: "https://example.invalid/config.yml".to_string(),
                    to: "http://169.254.169.254/".to_string(),
                }
                .into(),
            ),
            BivvyError::RefusedAddress(
                crate::config::ConnectRefusal::CloudMetadata {
                    url: "https://example.invalid/config.yml".to_string(),
                    host: "example.invalid".to_string(),
                    address: "100.100.100.200".parse().unwrap(),
                }
                .into(),
            ),
            BivvyError::RefusedTemplateSource(
                crate::config::ConnectRefusal::CloudMetadataName {
                    url: "https://metadata.google.internal/templates.yml".to_string(),
                    host: "metadata.google.internal".to_string(),
                }
                .into(),
            ),
            BivvyError::InvalidTemplateSourceUrl {
                message: "Invalid git template source URL: Unsupported git URL scheme: file:///tmp/templates".to_string(),
            },
        ];

        for err in cases {
            assert_eq!(exit_code_for_error(&err), EXIT_CONFIG_ERROR);
            assert_eq!(error_kind_for_error(&err), "config");
        }
    }

    #[test]
    fn template_error_maps_to_exit_5() {
        let err = BivvyError::UnknownTemplate {
            name: "missing".to_string(),
        };
        assert_eq!(exit_code_for_error(&err), EXIT_TEMPLATE_ERROR);
        assert_eq!(error_kind_for_error(&err), "template");
    }

    #[test]
    fn run_locked_maps_to_exit_6_blocked() {
        let err = BivvyError::RunLocked {
            step: "test".to_string(),
            workflow: "gate".to_string(),
            pid: 4242,
        };
        assert_eq!(exit_code_for_error(&err), EXIT_STEP_BLOCKED);
        assert_eq!(error_kind_for_error(&err), "blocked");
    }

    #[test]
    fn slot_unavailable_maps_to_exit_6_blocked() {
        let err = BivvyError::SlotUnavailable {
            message: "timed out waiting for 4/4 run slots".to_string(),
        };
        assert_eq!(exit_code_for_error(&err), EXIT_STEP_BLOCKED);
        assert_eq!(error_kind_for_error(&err), "blocked");
    }

    #[test]
    fn unsaved_step_results_map_to_exit_1_internal() {
        let err = BivvyError::StepResultsNotSaved {
            path: "step-results.json".into(),
            source: std::io::Error::other("disk full"),
        };
        assert_eq!(exit_code_for_error(&err), EXIT_INTERNAL_ERROR);
        assert_eq!(error_kind_for_error(&err), "internal");
    }

    #[test]
    fn engine_and_io_errors_map_to_exit_1() {
        let engine_cases = [
            BivvyError::StepExecutionError {
                step: "build".to_string(),
                message: "failed".to_string(),
            },
            BivvyError::CommandFailed {
                command: "cargo test".to_string(),
                code: Some(1),
                source: None,
            },
            BivvyError::RequirementMissing {
                requirement: "rustc".to_string(),
                message: "missing".to_string(),
            },
            BivvyError::RequirementCheckFailed {
                requirement: "rustc".to_string(),
                message: "probe failed".to_string(),
            },
            BivvyError::ShellError {
                message: "shell failed".to_string(),
            },
        ];

        for err in engine_cases {
            assert_eq!(exit_code_for_error(&err), EXIT_STEP_FAILURE);
            assert_eq!(error_kind_for_error(&err), "engine");
        }

        let io_err = BivvyError::Io(std::io::Error::other("disk full"));
        assert_eq!(exit_code_for_error(&io_err), EXIT_INTERNAL_ERROR);
        assert_eq!(error_kind_for_error(&io_err), "internal");

        let other_err = BivvyError::Other(anyhow::anyhow!("unexpected"));
        assert_eq!(exit_code_for_error(&other_err), EXIT_INTERNAL_ERROR);
        assert_eq!(error_kind_for_error(&other_err), "internal");
    }

    #[test]
    fn workflow_exit_codes_distinguish_success_failure_blocked_and_cancelled() {
        let ok = base_result();
        assert_eq!(exit_code_for_workflow(&ok), EXIT_SUCCESS);

        let mut cancelled = base_result();
        cancelled.success = false;
        cancelled.cancelled = true;
        assert_eq!(exit_code_for_workflow(&cancelled), EXIT_INTERRUPTED);

        let mut aborted = base_result();
        aborted.success = false;
        aborted.aborted = true;
        assert_eq!(exit_code_for_workflow(&aborted), EXIT_STEP_FAILURE);

        let mut blocked_only = base_result();
        blocked_only.success = false;
        blocked_only.has_blocked_steps = true;
        blocked_only
            .step_reports
            .push(blocked_report("gated", BlockReasonKind::PreconditionFailed));
        assert_eq!(exit_code_for_workflow(&blocked_only), EXIT_STEP_BLOCKED);

        let mut failed_and_blocked = base_result();
        failed_and_blocked.success = false;
        failed_and_blocked.has_blocked_steps = true;
        failed_and_blocked.steps.push(StepResult::failure(
            "build",
            Duration::from_millis(5),
            "exited 1".to_string(),
            None,
        ));
        failed_and_blocked
            .step_reports
            .push(blocked_report("test", BlockReasonKind::DependencyFailed));
        assert_eq!(
            exit_code_for_workflow(&failed_and_blocked),
            EXIT_STEP_FAILURE
        );

        let mut cancelled_and_aborted = base_result();
        cancelled_and_aborted.success = false;
        cancelled_and_aborted.cancelled = true;
        cancelled_and_aborted.aborted = true;
        cancelled_and_aborted.has_blocked_steps = true;
        assert_eq!(
            exit_code_for_workflow(&cancelled_and_aborted),
            EXIT_INTERRUPTED
        );

        let mut aborted_and_blocked = base_result();
        aborted_and_blocked.success = false;
        aborted_and_blocked.aborted = true;
        aborted_and_blocked.has_blocked_steps = true;
        assert_eq!(
            exit_code_for_workflow(&aborted_and_blocked),
            EXIT_STEP_FAILURE
        );

        let mut unspecified_failure = base_result();
        unspecified_failure.success = false;
        assert_eq!(
            exit_code_for_workflow(&unspecified_failure),
            EXIT_STEP_FAILURE
        );
    }
}
