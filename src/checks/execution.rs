//! Execution check evaluation.
//!
//! Runs a command and validates the result.

use super::check_folder::CheckFolder;
use super::{truncate_display, CheckResult, ValidationMode};

/// Evaluate an execution check.
///
/// Runs the command in a subprocess and validates the result according
/// to the validation mode:
/// - `Success`: command exits with code 0
/// - `Truthy`: command exits 0 AND produces non-empty stdout
/// - `Falsy`: command exits 0 AND produces empty stdout (or exits non-zero)
///
/// The result calls the command `shown`, because `command` can hold secret values.
pub(super) fn evaluate_execution<'a>(
    command: &str,
    shown: &str,
    validation: ValidationMode,
    folder: impl Into<CheckFolder<'a>>,
) -> CheckResult {
    let output = folder.into().shell_command(command).output();

    let output = match output {
        Ok(o) => o,
        Err(e) => {
            return CheckResult::failed(
                format!("\u{2717} {} failed to execute", truncate_display(shown, 50)),
                format!("Error: {}", e),
            );
        }
    };

    let exit_success = output.status.success();
    let stdout = match std::str::from_utf8(&output.stdout) {
        Ok(s) => s,
        Err(_) => {
            return CheckResult::failed(
                format!(
                    "\u{2717} {} produced invalid UTF-8 output",
                    truncate_display(shown, 50)
                ),
                "Command stdout was not valid UTF-8",
            );
        }
    };
    let stdout_trimmed = stdout.trim();

    match validation {
        ValidationMode::Success => {
            if exit_success {
                CheckResult::passed(format!(
                    "\u{2713} {} succeeded",
                    truncate_display(shown, 50)
                ))
            } else {
                let code = output.status.code().unwrap_or(-1);
                CheckResult::failed(
                    format!(
                        "\u{2717} {} failed (exit code {})",
                        truncate_display(shown, 50),
                        code
                    ),
                    "Exit code was non-zero",
                )
            }
        }
        ValidationMode::Truthy => {
            if exit_success && !stdout_trimmed.is_empty() {
                CheckResult::passed(format!(
                    "\u{2713} {} returned truthy output",
                    truncate_display(shown, 50)
                ))
            } else if !exit_success {
                let code = output.status.code().unwrap_or(-1);
                CheckResult::failed(
                    format!(
                        "\u{2717} {} failed (exit code {})",
                        truncate_display(shown, 50),
                        code
                    ),
                    "Command did not succeed",
                )
            } else {
                CheckResult::failed(
                    format!(
                        "\u{2717} {} returned empty output",
                        truncate_display(shown, 50)
                    ),
                    "Command succeeded but produced no stdout",
                )
            }
        }
        ValidationMode::Falsy => {
            if !exit_success || stdout_trimmed.is_empty() {
                CheckResult::passed(format!(
                    "\u{2713} {} returned falsy",
                    truncate_display(shown, 50)
                ))
            } else {
                CheckResult::failed(
                    format!(
                        "\u{2717} {} returned truthy output",
                        truncate_display(shown, 50)
                    ),
                    format!(
                        "Expected empty output, got: {}",
                        truncate_display(stdout_trimmed, 100)
                    ),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tempfile::TempDir;

    fn temp() -> TempDir {
        TempDir::new().unwrap()
    }

    fn evaluate(command: &str, validation: ValidationMode, folder: &Path) -> CheckResult {
        evaluate_execution(command, command, validation, folder)
    }

    #[test]
    fn success_passes_on_exit_zero() {
        let result = evaluate("exit 0", ValidationMode::Success, temp().path());
        assert!(result.passed_check());
        assert!(result.description.contains("succeeded"));
    }

    #[test]
    fn success_fails_on_exit_nonzero() {
        let result = evaluate("exit 1", ValidationMode::Success, temp().path());
        assert!(!result.passed_check());
        assert!(result.description.contains("failed"));
        assert!(result.description.contains("exit code 1"));
    }

    #[test]
    fn success_passes_with_real_command() {
        let tmp = temp();
        std::fs::write(tmp.path().join("test.txt"), "content").unwrap();
        let result = evaluate(
            &format!("test -f {}/test.txt", tmp.path().display()),
            ValidationMode::Success,
            tmp.path(),
        );
        assert!(result.passed_check());
    }

    #[test]
    fn truthy_passes_when_stdout_nonempty() {
        let result = evaluate("echo hello", ValidationMode::Truthy, temp().path());
        assert!(result.passed_check());
        assert!(result.description.contains("truthy"));
    }

    #[test]
    fn truthy_fails_when_stdout_empty() {
        let result = evaluate("true", ValidationMode::Truthy, temp().path());
        assert!(!result.passed_check());
        assert!(result.description.contains("empty output"));
    }

    #[test]
    fn truthy_fails_when_command_fails() {
        let result = evaluate("exit 1", ValidationMode::Truthy, temp().path());
        assert!(!result.passed_check());
        assert!(result.description.contains("failed"));
    }

    #[test]
    fn falsy_passes_when_stdout_empty() {
        let result = evaluate("true", ValidationMode::Falsy, temp().path());
        assert!(result.passed_check());
        assert!(result.description.contains("falsy"));
    }

    #[test]
    fn falsy_passes_when_command_fails() {
        let result = evaluate("exit 1", ValidationMode::Falsy, temp().path());
        assert!(result.passed_check());
    }

    #[test]
    fn falsy_fails_when_stdout_nonempty() {
        let result = evaluate("echo hello", ValidationMode::Falsy, temp().path());
        assert!(!result.passed_check());
        assert!(result.description.contains("truthy output"));
    }

    #[test]
    fn handles_nonexistent_command() {
        let result = evaluate(
            "nonexistent_cmd_xyz_12345",
            ValidationMode::Success,
            temp().path(),
        );
        assert!(!result.passed_check());
    }

    #[test]
    fn runs_in_project_root_directory() {
        let tmp = temp();
        std::fs::write(tmp.path().join("marker.txt"), "present").unwrap();
        let result = evaluate("test -f marker.txt", ValidationMode::Success, tmp.path());
        assert!(result.passed_check());
    }

    #[test]
    fn long_command_truncated_in_description() {
        let long_cmd = format!("echo {}", "a".repeat(100));
        let result = evaluate(&long_cmd, ValidationMode::Success, temp().path());
        assert!(result.description.len() < long_cmd.len() + 30);
    }

    /// Regression test for M7: a check command that emits invalid UTF-8
    /// must mark the check as failed with a clear "not valid UTF-8"
    /// message instead of letting `from_utf8_lossy` silently substitute
    /// `U+FFFD` and flip Truthy/Falsy validation.
    #[test]
    #[cfg(unix)]
    fn invalid_utf8_stdout_marks_check_failed() {
        let result = evaluate("printf '\\377'", ValidationMode::Truthy, temp().path());
        assert!(
            !result.passed_check(),
            "invalid UTF-8 must fail the check, got: {:?}",
            result.description
        );
        let combined = format!(
            "{}\n{}",
            result.description,
            result.details.as_deref().unwrap_or("")
        );
        assert!(
            combined.contains("UTF-8"),
            "expected message to mention UTF-8, got: {combined}"
        );
    }
}
