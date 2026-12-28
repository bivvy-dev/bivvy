//! Snapshot command implementation.
//!
//! The `bivvy snapshot` command manages named snapshots for change check baselines.
//!
//! Usage:
//!   bivvy snapshot <slug>                    # Capture snapshot for all change checks
//!   bivvy snapshot <slug> --step <name>      # Capture for a specific step
//!   bivvy snapshot <slug> --workflow <name>  # Capture for a specific workflow
//!   bivvy snapshot list                      # List all named snapshots
//!   bivvy snapshot delete <slug>             # Delete a named snapshot

use std::path::{Path, PathBuf};

use crate::checks::{change, change_target, Check};
use crate::config::{
    load_config, load_for_run_with_trust_and_warnings, load_included_workflow_files,
    load_project_config, resolve_workflow, BivvyConfig, ExtendsResolver, RemoteTrust,
};
use crate::error::{BivvyError, Result};
use crate::snapshots::{SnapshotKey, SnapshotStore};
use crate::state::ProjectId;
use crate::ui::UserInterface;

use super::dispatcher::{Command, CommandResult};

/// Arguments for the `snapshot` command.
///
/// Supports two modes:
/// - Subcommand mode: `bivvy snapshot list`, `bivvy snapshot delete <slug>`
/// - Direct capture mode: `bivvy snapshot <slug> [--step <name>] [--workflow <name>]`
#[derive(Debug, Clone, clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct SnapshotArgs {
    #[command(subcommand)]
    pub action: Option<SnapshotAction>,

    /// Snapshot name (slug) — captures a snapshot when provided directly
    pub slug: Option<String>,

    /// Capture for a specific step only
    #[arg(long)]
    pub step: Option<String>,

    /// Capture for a specific workflow's steps
    #[arg(long)]
    pub workflow: Option<String>,
}

/// Snapshot subcommands.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum SnapshotAction {
    /// List all named snapshots
    List,

    /// Delete a named snapshot
    Delete(SnapshotDeleteArgs),
}

/// Arguments for `bivvy snapshot delete`.
#[derive(Debug, Clone, clap::Args)]
pub struct SnapshotDeleteArgs {
    /// Snapshot name to delete
    pub slug: String,
}

/// The snapshot command implementation.
pub struct SnapshotCommand {
    project_root: PathBuf,
    args: SnapshotArgs,
    config_override: Option<PathBuf>,
    remote_trust: RemoteTrust,
}

impl SnapshotCommand {
    /// Create a new snapshot command.
    pub fn new(project_root: &Path, args: SnapshotArgs) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            args,
            config_override: None,
            remote_trust: RemoteTrust::default(),
        }
    }

    /// Set an override config path.
    pub fn with_config_override(mut self, config_override: Option<PathBuf>) -> Self {
        self.config_override = config_override;
        self
    }

    /// Set how remote `extends:` URLs that are not yet trusted are handled.
    pub fn with_remote_trust(mut self, remote_trust: RemoteTrust) -> Self {
        self.remote_trust = remote_trust;
        self
    }

    fn load_workflow_config(
        &self,
        workflow_name: &str,
        ui: &mut dyn UserInterface,
    ) -> Result<BivvyConfig> {
        let trust = self.remote_trust.without_prompt_when(!ui.is_interactive());
        let (config, warnings) = load_for_run_with_trust_and_warnings(
            &self.project_root,
            workflow_name,
            &ExtendsResolver::default(),
            trust.policy(),
            trust.store_path(),
            ui,
        )?;
        for warning in &warnings {
            ui.warning(warning);
        }
        Ok(config)
    }
}

impl Command for SnapshotCommand {
    fn execute(&self, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        let mut event_bus = crate::logging::EventBus::new();
        if let Ok(logger) = crate::logging::EventLogger::new(
            crate::logging::default_log_dir(),
            &format!(
                "sess_{}_snapshot",
                chrono::Utc::now().format("%Y%m%d%H%M%S"),
            ),
            crate::logging::RetentionPolicy::default(),
        ) {
            event_bus.add_consumer(Box::new(logger));
        }
        let start = std::time::Instant::now();

        event_bus.emit(&crate::logging::BivvyEvent::SessionStarted {
            command: "snapshot".to_string(),
            args: vec![],
            version: env!("CARGO_PKG_VERSION").to_string(),
            os: Some(std::env::consts::OS.to_string()),
            working_directory: Some(self.project_root.display().to_string()),
        });

        let cmd_result = if let Some(ref action) = self.args.action {
            match action {
                SnapshotAction::List => {
                    self.execute_list(ui, &mut event_bus)?;
                    CommandResult::success()
                }
                SnapshotAction::Delete(delete_args) => {
                    self.execute_delete(delete_args, ui, &mut event_bus)?;
                    CommandResult::success()
                }
            }
        } else if let Some(ref slug) = self.args.slug {
            self.execute_capture(
                slug,
                &self.args.step,
                &self.args.workflow,
                ui,
                &mut event_bus,
            )?
        } else {
            ui.error(
                "Missing snapshot name. Usage: bivvy snapshot <slug>, bivvy snapshot list, or bivvy snapshot delete <slug>",
            );
            return Ok(CommandResult::failure(2));
        };

        event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
            exit_code: cmd_result.exit_code,
            duration_ms: start.elapsed().as_millis() as u64,
        });

        Ok(cmd_result)
    }
}

impl SnapshotCommand {
    fn execute_capture(
        &self,
        slug: &str,
        step_filter: &Option<String>,
        workflow_filter: &Option<String>,
        ui: &mut dyn UserInterface,
        event_bus: &mut crate::logging::EventBus,
    ) -> Result<CommandResult> {
        let project_id = ProjectId::from_path(&self.project_root)?;
        let mut store = SnapshotStore::load_for_project(&project_id);

        let config = if let Some(ref override_path) = self.config_override {
            match load_config(&self.project_root, Some(override_path)) {
                Ok(c) => c,
                Err(BivvyError::ConfigNotFound { .. }) => {
                    ui.error("No configuration found. Run 'bivvy init' first.");
                    return Ok(CommandResult::failure(2));
                }
                Err(e) => return Err(e),
            }
        } else if let Some(ref workflow_name) = workflow_filter {
            match self.load_workflow_config(workflow_name, ui) {
                Ok(c) => c,
                Err(BivvyError::ConfigNotFound { .. }) => {
                    ui.error("No configuration found. Run 'bivvy init' first.");
                    return Ok(CommandResult::failure(2));
                }
                Err(e) => return Err(e),
            }
        } else {
            match load_project_config(&self.project_root) {
                Ok(mut c) => {
                    load_included_workflow_files(&self.project_root, &mut c)?;
                    c
                }
                Err(BivvyError::ConfigNotFound { .. }) => {
                    ui.error("No configuration found. Run 'bivvy init' first.");
                    return Ok(CommandResult::failure(2));
                }
                Err(e) => return Err(e),
            }
        };

        let step_names: Vec<String> = if let Some(ref step_name) = step_filter {
            if !config.steps.contains_key(step_name) {
                ui.error(&format!("Unknown step: {}", step_name));
                return Ok(CommandResult::failure(1));
            }
            vec![step_name.clone()]
        } else if let Some(ref workflow_name) = workflow_filter {
            match resolve_workflow(&config, workflow_name) {
                Ok(resolved) => resolved.step_names(),
                Err(BivvyError::ConfigValidationError { message }) => {
                    ui.error(&message);
                    return Ok(CommandResult::failure(1));
                }
                Err(e) => return Err(e),
            }
        } else if config.workflows.contains_key("default") {
            match resolve_workflow(&config, "default") {
                Ok(resolved) => resolved.step_names(),
                Err(BivvyError::ConfigValidationError { message }) => {
                    ui.error(&message);
                    return Ok(CommandResult::failure(1));
                }
                Err(e) => return Err(e),
            }
        } else {
            config.steps.keys().cloned().collect()
        };

        let active_workflow = if let Some(ref wf) = workflow_filter {
            Some(wf.as_str())
        } else if step_filter.is_none() && config.workflows.contains_key("default") {
            Some("default")
        } else {
            None
        };

        let mut captured = 0;
        for step_name in &step_names {
            let Some(step_config) = config.steps.get(step_name) else {
                continue;
            };

            let checks = collect_change_checks(step_config);
            for check in &checks {
                let Check::Change {
                    target,
                    kind,
                    scope,
                    ..
                } = check
                else {
                    continue;
                };

                if change_target::compares_own_inputs(target, *kind, &self.project_root) {
                    ui.warning(&format!(
                        "Step '{step_name}' compares '{target}' with its last run, so it has no snapshot."
                    ));
                    continue;
                }

                let config_hash = check.config_hash();
                let key = match (scope, active_workflow) {
                    (crate::checks::SnapshotScope::Workflow, Some(wf)) => {
                        SnapshotKey::workflow(step_name.as_str(), wf, &config_hash)
                    }
                    _ => SnapshotKey::project(step_name.as_str(), &config_hash),
                };

                match change::hash_target(target, kind, &self.project_root) {
                    Ok(hash) => {
                        store.capture_named(&key, slug, hash.clone(), target.clone());

                        event_bus.emit(&crate::logging::BivvyEvent::SnapshotCaptured {
                            slug: slug.to_string(),
                            step: step_name.clone(),
                            target: target.clone(),
                            hash: hash.clone(),
                        });

                        ui.success(&format!(
                            "Captured snapshot '{}' for {}: {} ({})",
                            slug,
                            step_name,
                            target,
                            &hash[..16.min(hash.len())],
                        ));
                        captured += 1;
                    }
                    Err(e) => {
                        ui.warning(&format!(
                            "Could not hash target '{}' for step '{}': {}",
                            target, step_name, e,
                        ));
                    }
                }
            }
        }

        if captured == 0 {
            ui.warning("No change checks found to snapshot.");
        } else {
            store.save()?;
        }

        Ok(CommandResult::success())
    }

    fn execute_list(
        &self,
        ui: &mut dyn UserInterface,
        _event_bus: &mut crate::logging::EventBus,
    ) -> Result<()> {
        let project_id = ProjectId::from_path(&self.project_root)?;
        let mut store = SnapshotStore::load_for_project(&project_id);

        let snapshots = store.list_named();
        if snapshots.is_empty() {
            ui.message("No named snapshots.");
            return Ok(());
        }

        ui.message(&format!("{} snapshot(s):", snapshots.len()));
        for snap in &snapshots {
            ui.message(&format!(
                "  {} — step: {}, target: {}, captured: {}",
                snap.slug, snap.step, snap.target, snap.captured_at,
            ));
        }

        Ok(())
    }

    fn execute_delete(
        &self,
        args: &SnapshotDeleteArgs,
        ui: &mut dyn UserInterface,
        _event_bus: &mut crate::logging::EventBus,
    ) -> Result<()> {
        let project_id = ProjectId::from_path(&self.project_root)?;
        let mut store = SnapshotStore::load_for_project(&project_id);

        if store.delete_named(&args.slug) {
            store.save()?;
            ui.success(&format!("Deleted snapshot '{}'.", args.slug));
        } else {
            ui.error(&format!("Snapshot '{}' not found.", args.slug));
        }

        Ok(())
    }
}

/// Collect all change checks from a step config (from both new and legacy fields).
fn collect_change_checks(step: &crate::config::StepConfig) -> Vec<Check> {
    let mut checks = Vec::new();

    if let Some(ref check) = step.execution.check {
        collect_change_checks_recursive(check, &mut checks);
    }
    for check in step.execution.checks.iter().flatten() {
        collect_change_checks_recursive(check, &mut checks);
    }
    if let Some(ref precondition) = step.execution.precondition {
        collect_change_checks_recursive(precondition, &mut checks);
    }

    checks
}

fn collect_change_checks_recursive(check: &Check, out: &mut Vec<Check>) {
    match check {
        Check::Change { .. } => out.push(check.clone()),
        Check::All { checks, .. } | Check::Any { checks, .. } => {
            for c in checks {
                collect_change_checks_recursive(c, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::ChangeKind;

    #[test]
    fn collect_change_checks_finds_nested() {
        let step = crate::config::StepConfig {
            execution: crate::config::ExecutionConfig {
                checks: Some(vec![
                    Check::Presence {
                        name: None,
                        target: Some("node_modules".to_string()),
                        kind: None,
                        command: None,
                    },
                    Check::Change {
                        name: None,
                        target: "Gemfile.lock".to_string(),
                        kind: ChangeKind::File,
                        on_change: Default::default(),
                        require_step: None,
                        baseline: Default::default(),
                        baseline_snapshot: None,
                        baseline_git: None,
                        size_limit: Default::default(),
                        scope: Default::default(),
                    },
                ]),
                ..Default::default()
            },
            ..Default::default()
        };

        let checks = collect_change_checks(&step);
        assert_eq!(checks.len(), 1);
        assert!(matches!(checks[0], Check::Change { .. }));
    }

    #[test]
    fn collect_change_checks_empty_when_no_changes() {
        let step = crate::config::StepConfig::default();
        assert!(collect_change_checks(&step).is_empty());
    }

    #[test]
    fn collect_change_checks_includes_precondition() {
        let step = crate::config::StepConfig {
            execution: crate::config::ExecutionConfig {
                precondition: Some(Check::Change {
                    name: None,
                    target: "schema.sql".to_string(),
                    kind: ChangeKind::File,
                    on_change: Default::default(),
                    require_step: None,
                    baseline: Default::default(),
                    baseline_snapshot: Some("approved".to_string()),
                    baseline_git: None,
                    size_limit: Default::default(),
                    scope: Default::default(),
                }),
                ..Default::default()
            },
            ..Default::default()
        };

        let checks = collect_change_checks(&step);
        assert_eq!(checks.len(), 1);
        assert!(matches!(checks[0], Check::Change { .. }));
    }

    #[test]
    fn capture_respects_workflow_scope_on_change_precondition() {
        let project = tempfile::TempDir::new().unwrap();
        let bivvy_dir = project.path().join(".bivvy");
        std::fs::create_dir_all(&bivvy_dir).unwrap();
        std::fs::write(
            project.path().join("schema.sql"),
            "CREATE TABLE t (id INT);",
        )
        .unwrap();
        std::fs::write(
            bivvy_dir.join("config.yml"),
            r#"
steps:
  migrate:
    command: "echo ok"
    precondition:
      type: change
      target: "schema.sql"
      on_change: fail
      baseline_snapshot: approved
      scope: workflow
workflows:
  ci:
    steps: [migrate]
"#,
        )
        .unwrap();

        let args = SnapshotArgs {
            slug: Some("approved".to_string()),
            step: None,
            workflow: Some("ci".to_string()),
            action: None,
        };
        let cmd = SnapshotCommand::new(project.path(), args);
        let mut ui = crate::ui::MockUI::new();
        let result = crate::cli::commands::Command::execute(&cmd, &mut ui).unwrap();
        assert_eq!(result.exit_code, 0);

        let config = crate::config::load_merged_config(project.path()).unwrap();
        let precond = config.steps["migrate"]
            .execution
            .precondition
            .as_ref()
            .unwrap();
        let project_id = ProjectId::from_path(project.path()).unwrap();
        let mut store = SnapshotStore::load_for_project(&project_id);
        let wf_key = SnapshotKey::workflow("migrate", "ci", precond.config_hash());
        assert!(store.get_baseline(&wf_key, "approved").is_some());
    }

    #[test]
    fn snapshot_workflow_refuses_untrusted_extends_without_downloading() {
        use httpmock::prelude::*;

        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body("app_name: Base\n");
        });
        let url = server.url("/base.yml");
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".bivvy")).unwrap();
        std::fs::write(
            temp.path().join(".bivvy/config.yml"),
            format!("app_name: Test\nextends:\n  - url: {url}\n"),
        )
        .unwrap();
        let trust_dir = tempfile::TempDir::new().unwrap();
        let trust = crate::config::RemoteTrust::new(
            crate::config::TrustPolicy::Reject,
            trust_dir.path().join("trusted_urls.yml"),
        );
        let cmd = SnapshotCommand::new(
            temp.path(),
            SnapshotArgs {
                action: None,
                slug: Some("baseline".to_string()),
                step: None,
                workflow: Some("default".to_string()),
            },
        )
        .with_remote_trust(trust);
        let mut ui = crate::ui::MockUI::new();

        let result = cmd.execute(&mut ui);

        assert!(
            matches!(result, Err(BivvyError::UntrustedUrl { url: ref refused, .. }) if *refused == url),
            "expected UntrustedUrl for {url}"
        );
        mock.assert_calls(0);
    }
}
