//! Cancel command implementation.
//!
//! The `bivvy cancel` command stops an active locked run in the current
//! worktree, terminates its process tree immediately, records the run as
//! cancelled, and removes the lock.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::cli::args::CancelArgs;
use crate::error::Result;
use crate::runner::{cancel_active_run, CancelOutcome};
use crate::ui::UserInterface;

use super::dispatcher::{Command, CommandResult};

/// The cancel command implementation.
pub struct CancelCommand {
    project_root: PathBuf,
    args: CancelArgs,
}

impl CancelCommand {
    /// Create a new cancel command for `project_root`.
    pub fn new(project_root: &Path, args: CancelArgs) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            args,
        }
    }

    /// Return the project root path.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Return the command arguments.
    pub fn args(&self) -> &CancelArgs {
        &self.args
    }
}

impl Command for CancelCommand {
    fn execute(&self, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        let outcome = cancel_active_run(
            &self.project_root,
            self.args.workflow.as_deref(),
            self.args.step.as_deref(),
        )?;

        if self.args.json {
            let payload = match outcome {
                CancelOutcome::Cancelled(info) => json!({
                    "cancelled": true,
                    "pid": info.pid,
                    "workflow": info.workflow,
                    "step": info.step,
                    "tree": info.tree,
                    "worktree": info.worktree.display().to_string(),
                }),
                CancelOutcome::NoActiveRun => json!({
                    "cancelled": false,
                    "reason": "no_active_run",
                }),
                CancelOutcome::WorkflowMismatch { active } => json!({
                    "cancelled": false,
                    "reason": "workflow_mismatch",
                    "active_workflow": active.workflow,
                    "active_step": active.step,
                    "active_pid": active.pid,
                }),
                CancelOutcome::StepMismatch { active } => json!({
                    "cancelled": false,
                    "reason": "step_mismatch",
                    "active_workflow": active.workflow,
                    "active_step": active.step,
                    "active_pid": active.pid,
                }),
            };
            let rendered = serde_json::to_string_pretty(&payload)
                .map_err(|e| anyhow::anyhow!("JSON serialization failed: {e}"))?;
            ui.message(&rendered);
            return Ok(CommandResult::success());
        }

        match outcome {
            CancelOutcome::Cancelled(info) => {
                ui.success(&format!(
                    "Cancelled step '{}' in workflow '{}' (pid {}).",
                    info.step, info.workflow, info.pid
                ));
            }
            CancelOutcome::NoActiveRun => {
                if let Some(ref wf) = self.args.workflow {
                    ui.message(&format!("No active run for workflow '{}'.", wf));
                } else {
                    ui.message("No active run to cancel.");
                }
            }
            CancelOutcome::WorkflowMismatch { active } => {
                let requested = self.args.workflow.as_deref().unwrap_or("");
                ui.message(&format!(
                    "No active run for workflow '{}' (active: '{}' / '{}', pid {}).",
                    requested, active.workflow, active.step, active.pid
                ));
            }
            CancelOutcome::StepMismatch { active } => {
                let requested = self.args.step.as_deref().unwrap_or("");
                ui.message(&format!(
                    "No active run for step '{}' (active: '{}' / '{}', pid {}).",
                    requested, active.workflow, active.step, active.pid
                ));
            }
        }

        Ok(CommandResult::success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::RunLockGuard;
    use crate::ui::MockUI;
    use tempfile::TempDir;

    #[test]
    fn cancel_command_accessors() {
        let temp = TempDir::new().unwrap();
        let args = CancelArgs {
            workflow: Some("commit-check".to_string()),
            step: Some("test".to_string()),
            json: true,
        };
        let cmd = CancelCommand::new(temp.path(), args);
        assert_eq!(cmd.project_root(), temp.path());
        assert_eq!(cmd.args().workflow.as_deref(), Some("commit-check"));
        assert_eq!(cmd.args().step.as_deref(), Some("test"));
        assert!(cmd.args().json);
    }

    #[test]
    fn cancel_no_active_run_human_and_json() {
        let temp = TempDir::new().unwrap();

        let mut ui = MockUI::new();
        let cmd = CancelCommand::new(temp.path(), CancelArgs::default());
        let res = cmd.execute(&mut ui).unwrap();
        assert!(res.success);
        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("No active run to cancel.")));

        let mut wf_ui = MockUI::new();
        let wf_cmd = CancelCommand::new(
            temp.path(),
            CancelArgs {
                workflow: Some("commit-check".to_string()),
                ..Default::default()
            },
        );
        assert!(wf_cmd.execute(&mut wf_ui).unwrap().success);
        assert!(wf_ui
            .messages()
            .iter()
            .any(|m| m.contains("No active run for workflow 'commit-check'.")));

        let mut json_ui = MockUI::new();
        let json_cmd = CancelCommand::new(
            temp.path(),
            CancelArgs {
                json: true,
                ..Default::default()
            },
        );
        assert!(json_cmd.execute(&mut json_ui).unwrap().success);
        let parsed: serde_json::Value =
            serde_json::from_str(&json_ui.messages().join("\n")).unwrap();
        assert_eq!(parsed["cancelled"], false);
        assert_eq!(parsed["reason"], "no_active_run");
    }

    #[test]
    fn cancel_workflow_and_step_mismatch_reports_active_run() {
        let temp = TempDir::new().unwrap();
        let _guard = RunLockGuard::acquire(temp.path(), "commit-check", "test", None).unwrap();

        let mut wf_ui = MockUI::new();
        let wf_cmd = CancelCommand::new(
            temp.path(),
            CancelArgs {
                workflow: Some("other".to_string()),
                json: true,
                ..Default::default()
            },
        );
        assert!(wf_cmd.execute(&mut wf_ui).unwrap().success);
        let wf_json: serde_json::Value =
            serde_json::from_str(&wf_ui.messages().join("\n")).unwrap();
        assert_eq!(wf_json["cancelled"], false);
        assert_eq!(wf_json["reason"], "workflow_mismatch");
        assert_eq!(wf_json["active_workflow"], "commit-check");

        let mut step_ui = MockUI::new();
        let step_cmd = CancelCommand::new(
            temp.path(),
            CancelArgs {
                workflow: Some("commit-check".to_string()),
                step: Some("lint".to_string()),
                json: true,
            },
        );
        assert!(step_cmd.execute(&mut step_ui).unwrap().success);
        let step_json: serde_json::Value =
            serde_json::from_str(&step_ui.messages().join("\n")).unwrap();
        assert_eq!(step_json["cancelled"], false);
        assert_eq!(step_json["reason"], "step_mismatch");
        assert_eq!(step_json["active_step"], "test");

        let mut human_ui = MockUI::new();
        let human_cmd = CancelCommand::new(
            temp.path(),
            CancelArgs {
                workflow: Some("other".to_string()),
                ..Default::default()
            },
        );
        assert!(human_cmd.execute(&mut human_ui).unwrap().success);
        assert!(human_ui
            .messages()
            .iter()
            .any(|m| m.contains("No active run for workflow 'other'")));

        let mut human_step_ui = MockUI::new();
        let human_step_cmd = CancelCommand::new(
            temp.path(),
            CancelArgs {
                step: Some("lint".to_string()),
                ..Default::default()
            },
        );
        assert!(human_step_cmd.execute(&mut human_step_ui).unwrap().success);
        assert!(human_step_ui
            .messages()
            .iter()
            .any(|m| m.contains("No active run for step 'lint'")));
    }
}
