//! Silent display and UI adapters used by `bivvy run --json`.
//!
//! Suppresses all human-readable workflow chrome, step status lines, spinners,
//! and error blocks so stdout carries only the final JSON payload and stderr
//! carries only structured JSON errors when pre-run failures occur.

use std::time::Duration;

use crate::error::Result;
use crate::shell::OutputLine;
use crate::steps::StepStatus;
use crate::ui::{
    OutputMode, OutputWriter, ProgressDisplay, Prompt, PromptResult, Prompter, SpinnerFactory,
    SpinnerHandle, UiState,
};

use super::step::StepDisplay;
use super::workflow::WorkflowDisplay;
use super::{RunHeader, RunSummary};

/// Workflow display that emits no human-readable output.
#[derive(Debug, Default)]
pub struct SilentWorkflowDisplay;

impl SilentWorkflowDisplay {
    /// Construct a new silent workflow display.
    pub fn new() -> Self {
        Self
    }
}

impl WorkflowDisplay for SilentWorkflowDisplay {
    fn show_run_header(&mut self, _hdr: &RunHeader) {}

    fn start_progress(&mut self, _total: usize) {}

    fn update_progress(&mut self, _current: usize, _total: usize, _elapsed: Duration) {}

    fn finish_progress(&mut self) {}

    fn show_run_summary(&mut self, _summary: &RunSummary) {}

    fn begin_step(&mut self, index: usize, total: usize) -> Box<dyn StepDisplay> {
        Box::new(SilentStepDisplay::new(index, total))
    }

    fn message(&mut self, _msg: &str) {}

    fn hint(&mut self, _hint: &str) {}
}

/// Per-step display that emits no human-readable output and never streams live output.
#[derive(Debug)]
pub struct SilentStepDisplay {
    step_number: String,
    step_indent: usize,
}

impl SilentStepDisplay {
    /// Construct a new silent step display.
    pub fn new(index: usize, total: usize) -> Self {
        let step_number = format!("[{}/{}]", index + 1, total);
        let step_indent = step_number.chars().count() + 1;
        Self {
            step_number,
            step_indent,
        }
    }
}

impl OutputWriter for SilentStepDisplay {
    fn message(&mut self, _msg: &str) {}
    fn success(&mut self, _msg: &str) {}
    fn warning(&mut self, _msg: &str) {}
    fn error(&mut self, _msg: &str) {}
    fn show_hint(&mut self, _hint: &str) {}
    fn show_error_block(
        &mut self,
        _command: &str,
        _output: &str,
        _hint: Option<&str>,
        _indent: usize,
    ) {
    }
}

impl Prompter for SilentStepDisplay {
    fn prompt(&mut self, prompt: &Prompt) -> Result<PromptResult> {
        crate::ui::prompts::resolve_non_interactive_prompt(prompt)
    }
}

impl StepDisplay for SilentStepDisplay {
    fn show_step_header(&mut self, _step_name: &str, _title: Option<&str>) {}

    fn start_running(&mut self, _command: &str) {}

    fn update_live_output(&mut self, _line: OutputLine) {}

    fn finish(&mut self, _status: StepStatus, _duration: Option<Duration>, _detail: Option<&str>) {}

    fn finish_and_clear(&mut self) {}

    fn output_mode(&self) -> OutputMode {
        OutputMode::Silent
    }

    fn step_indent(&self) -> usize {
        self.step_indent
    }

    fn step_number(&self) -> &str {
        &self.step_number
    }

    fn is_interactive(&self) -> bool {
        false
    }
}

/// Non-interactive UI adapter that suppresses all stdout and stderr output.
#[derive(Debug, Default)]
pub struct SilentRunUI;

impl SilentRunUI {
    /// Construct a new silent run UI.
    pub fn new() -> Self {
        Self
    }
}

impl OutputWriter for SilentRunUI {
    fn message(&mut self, _msg: &str) {}
    fn success(&mut self, _msg: &str) {}
    fn warning(&mut self, _msg: &str) {}
    fn error(&mut self, _msg: &str) {}
    fn show_hint(&mut self, _hint: &str) {}
    fn show_error_block(
        &mut self,
        _command: &str,
        _output: &str,
        _hint: Option<&str>,
        _indent: usize,
    ) {
    }
}

impl Prompter for SilentRunUI {
    fn prompt(&mut self, prompt: &Prompt) -> Result<PromptResult> {
        crate::ui::prompts::resolve_non_interactive_prompt(prompt)
    }
}

impl SpinnerFactory for SilentRunUI {
    fn start_spinner(&mut self, _message: &str) -> Box<dyn SpinnerHandle> {
        Box::new(SilentSpinner)
    }
}

impl ProgressDisplay for SilentRunUI {
    fn show_header(&mut self, _title: &str) {}
    fn show_progress(&mut self, _current: usize, _total: usize) {}
}

impl UiState for SilentRunUI {
    fn output_mode(&self) -> OutputMode {
        OutputMode::Silent
    }

    fn is_interactive(&self) -> bool {
        false
    }

    fn set_output_mode(&mut self, _mode: OutputMode) {}
}

struct SilentSpinner;

impl SpinnerHandle for SilentSpinner {
    fn set_message(&mut self, _msg: &str) {}
    fn finish_success(&mut self, _msg: &str) {}
    fn finish_error(&mut self, _msg: &str) {}
    fn finish_skipped(&mut self, _msg: &str) {}
    fn finish_and_clear(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::BivvyError;
    use crate::ui::PromptType;

    #[test]
    fn silent_workflow_display_and_step_display_are_non_interactive_and_silent() {
        let mut wd = SilentWorkflowDisplay::new();
        wd.show_run_header(&RunHeader {
            app_name: "app".to_string(),
            version: "1.0.0".to_string(),
            workflow: Some("default".to_string()),
            step_count: 1,
            env_name: "development".to_string(),
        });
        wd.start_progress(1);
        wd.update_progress(1, 1, Duration::from_millis(5));
        wd.finish_progress();
        wd.show_run_summary(&RunSummary {
            step_results: Vec::new(),
            total_duration: Duration::from_millis(5),
            steps_run: 0,
            steps_skipped: 0,
            steps_satisfied: 0,
            success: true,
            failed_steps: Vec::new(),
        });
        wd.message("ignored");
        wd.hint("ignored");

        let mut sd = wd.begin_step(0, 2);
        assert!(!sd.is_interactive());
        assert_eq!(sd.output_mode(), OutputMode::Silent);
        assert_eq!(sd.step_number(), "[1/2]");
        assert_eq!(sd.step_indent(), 6);
        assert!(sd.live_output_callback().is_none());
        sd.show_step_header("step", Some("Step"));
        sd.start_running("git status");
        sd.update_live_output(OutputLine::Stdout("ok".to_string()));
        sd.finish(StepStatus::Completed, Some(Duration::from_millis(1)), None);
        sd.finish_and_clear();
        sd.message("m");
        sd.success("s");
        sd.warning("w");
        sd.error("e");
        sd.show_hint("h");
        sd.show_error_block("cmd", "out", None, 2);

        let sd_with_default = Prompt {
            key: "bivvy_silent_step_prompt_default".to_string(),
            question: "q".to_string(),
            prompt_type: PromptType::Input,
            default: Some("step_val".to_string()),
        };
        assert_eq!(sd.prompt(&sd_with_default).unwrap().as_string(), "step_val");

        let sd_missing = Prompt {
            key: "bivvy_silent_step_prompt_missing".to_string(),
            question: "q".to_string(),
            prompt_type: PromptType::Input,
            default: None,
        };
        match sd.prompt(&sd_missing).unwrap_err() {
            BivvyError::ConfigValidationError { message } => {
                assert_eq!(
                    message,
                    "Cannot prompt for 'bivvy_silent_step_prompt_missing' in non-interactive mode (no default value)"
                );
            }
            other => panic!("expected ConfigValidationError, got {other:?}"),
        }
    }

    #[test]
    fn silent_run_ui_resolves_defaults_and_rejects_missing_defaults() {
        let mut ui = SilentRunUI::new();
        assert!(!ui.is_interactive());
        assert_eq!(ui.output_mode(), OutputMode::Silent);
        ui.set_output_mode(OutputMode::Verbose);
        assert_eq!(ui.output_mode(), OutputMode::Silent);
        ui.message("m");
        ui.success("s");
        ui.warning("w");
        ui.error("e");
        ui.show_hint("h");
        ui.show_error_block("cmd", "out", None, 2);
        ui.show_header("hdr");
        ui.show_progress(1, 2);
        let mut sp = ui.start_spinner("spin");
        sp.set_message("msg");
        sp.finish_success("ok");
        sp.finish_error("err");
        sp.finish_skipped("skip");
        sp.finish_and_clear();

        let with_default = Prompt {
            key: "bivvy_silent_ui_prompt_default".to_string(),
            question: "q".to_string(),
            prompt_type: PromptType::Input,
            default: Some("val".to_string()),
        };
        assert_eq!(ui.prompt(&with_default).unwrap().as_string(), "val");

        let multiselect = Prompt {
            key: "bivvy_silent_ui_prompt_multiselect".to_string(),
            question: "q".to_string(),
            prompt_type: PromptType::MultiSelect { options: vec![] },
            default: Some("a, b".to_string()),
        };
        assert_eq!(ui.prompt(&multiselect).unwrap().as_string(), "a,b");

        let no_default = Prompt {
            key: "bivvy_silent_ui_prompt_missing".to_string(),
            question: "q".to_string(),
            prompt_type: PromptType::Input,
            default: None,
        };
        match ui.prompt(&no_default).unwrap_err() {
            BivvyError::ConfigValidationError { message } => {
                assert_eq!(
                    message,
                    "Cannot prompt for 'bivvy_silent_ui_prompt_missing' in non-interactive mode (no default value)"
                );
            }
            other => panic!("expected ConfigValidationError, got {other:?}"),
        }
    }
}
