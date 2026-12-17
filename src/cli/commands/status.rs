//! Status command implementation.
//!
//! The `bivvy status` command shows current setup status.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use crate::cli::args::StatusArgs;
use crate::config::{
    any_workflow_has_includes, build_workflow_tree, load_config, load_for_run,
    load_included_workflow_files, load_project_config, WorkflowTreeItem, WorkflowTreeNode,
};
use crate::environment::resolver::ResolvedEnvironment;
use crate::error::{BivvyError, Result};
use crate::requirements::checker::GapChecker;
use crate::requirements::probe::EnvironmentProbe;
use crate::requirements::registry::RequirementRegistry;
use crate::requirements::status::RequirementStatus;
use crate::runner::{inspect_active_run, RunLockInfo};
use crate::state::{ProjectId, StateStore, StepStatus};
use crate::ui::theme::BivvyTheme;
use crate::ui::{format_relative_time, hints, OutputMode, StatusKind, UserInterface};

use super::dispatcher::{Command, CommandResult};

/// The status command implementation.
pub struct StatusCommand {
    project_root: PathBuf,
    args: StatusArgs,
    config_override: Option<PathBuf>,
}

impl StatusCommand {
    /// Create a new status command.
    pub fn new(project_root: &Path, args: StatusArgs) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            args,
            config_override: None,
        }
    }

    /// Set an override config path.
    pub fn with_config_override(mut self, config_override: Option<PathBuf>) -> Self {
        self.config_override = config_override;
        self
    }

    /// Get the project root path.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Get the command arguments.
    pub fn args(&self) -> &StatusArgs {
        &self.args
    }

    /// Resolve the target environment using the priority chain.
    ///
    /// Returns the resolved environment alongside any detection warnings
    /// the caller should route to the UI.
    fn resolve_environment(
        &self,
        config: &crate::config::BivvyConfig,
    ) -> (ResolvedEnvironment, Vec<String>) {
        ResolvedEnvironment::resolve_from_config(self.args.env.as_deref(), &config.settings)
    }
}

impl StatusCommand {
    /// Fast active-run check for worktree hooks (`bivvy status --active`).
    fn execute_active_only(&self, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        let active_run = inspect_active_run(&self.project_root)?;
        let workflow_filter = self.args.effective_workflow();
        let step_filter = self.args.step.as_deref();

        let matched = active_run.filter(|info| {
            workflow_filter.is_none_or(|wf| info.workflow == wf)
                && step_filter.is_none_or(|step| info.step == step)
        });

        if self.args.json {
            let payload = match matched {
                Some(info) => json!({
                    "active": true,
                    "pid": info.pid,
                    "workflow": info.workflow,
                    "step": info.step,
                    "tree": info.tree,
                    "started_at": info.started_at.to_rfc3339(),
                    "worktree": info.worktree.display().to_string(),
                }),
                None => json!({
                    "active": false,
                }),
            };
            let json_str = serde_json::to_string_pretty(&payload)
                .map_err(|e| anyhow::anyhow!("JSON serialization failed: {e}"))?;
            ui.message(&json_str);
            return Ok(CommandResult::success());
        }

        match matched {
            Some(info) => {
                ui.message(&format!("Active run: {}", format_active_run_summary(&info)));
            }
            None => {
                ui.message("No active run.");
            }
        }

        Ok(CommandResult::success())
    }

    /// Produce JSON output for the status command.
    fn execute_json(
        &self,
        ui: &mut dyn UserInterface,
        config: &crate::config::BivvyConfig,
        state: &StateStore,
        resolved_env: &ResolvedEnvironment,
        active_run: Option<&RunLockInfo>,
    ) -> Result<CommandResult> {
        let app_name = config.app_name.as_deref().unwrap_or("Bivvy Setup");

        // Build step statuses
        let step_names: Vec<&String> = if let Some(ref step_name) = self.args.step {
            if config.steps.contains_key(step_name) {
                vec![step_name]
            } else {
                let err = json!({ "error": format!("Unknown step: {}", step_name) });
                ui.message(
                    &serde_json::to_string_pretty(&err)
                        .map_err(|e| anyhow::anyhow!("JSON serialization failed: {e}"))?,
                );
                return Ok(CommandResult::failure(1));
            }
        } else {
            config.steps.keys().collect()
        };

        let steps: Vec<serde_json::Value> = step_names
            .iter()
            .map(|name| step_status_json(name, config, state, resolved_env))
            .collect();

        let effective_workflow = self.args.effective_workflow();
        let workflow_json = if self.args.step.is_none() {
            if let Some(workflow_name) = effective_workflow {
                let Some(tree) = build_workflow_tree(config, workflow_name) else {
                    let err = json!({ "error": format!("Unknown workflow: {}", workflow_name) });
                    ui.message(
                        &serde_json::to_string_pretty(&err)
                            .map_err(|e| anyhow::anyhow!("JSON serialization failed: {e}"))?,
                    );
                    return Ok(CommandResult::failure(1));
                };
                Some(workflow_tree_status_json(
                    &tree,
                    config,
                    state,
                    resolved_env,
                    true,
                ))
            } else {
                None
            }
        } else {
            None
        };

        let workflows_json = if self.args.step.is_none()
            && effective_workflow.is_none()
            && any_workflow_has_includes(config)
        {
            let mut names: Vec<&String> = config.workflows.keys().collect();
            names.sort();
            let list: Vec<serde_json::Value> = names
                .into_iter()
                .filter_map(|name| build_workflow_tree(config, name))
                .map(|tree| workflow_tree_status_json(&tree, config, state, resolved_env, true))
                .collect();
            Some(list)
        } else {
            None
        };

        // Build requirements
        let all_reqs: HashSet<String> = config
            .steps
            .values()
            .flat_map(|s| s.requires.iter().cloned())
            .collect();

        let requirements: Vec<serde_json::Value> = if !all_reqs.is_empty() {
            let probe = EnvironmentProbe::run();
            let req_registry = RequirementRegistry::new().with_custom(&config.requirements);
            let mut gap_checker = GapChecker::new(&req_registry, &probe, &self.project_root);

            let mut sorted_reqs: Vec<&str> = all_reqs.iter().map(|s| s.as_str()).collect();
            sorted_reqs.sort();

            sorted_reqs
                .iter()
                .map(|req_name| {
                    let status = gap_checker.check_one(req_name);
                    let (status_str, detail) = json_requirement_status(&status);
                    let mut obj = json!({
                        "name": req_name,
                        "status": status_str,
                    });
                    if let Some(d) = detail {
                        obj["detail"] = json!(d);
                    }
                    obj
                })
                .collect()
        } else {
            Vec::new()
        };

        let active_run_json = match active_run {
            Some(info) => json!({
                "pid": info.pid,
                "workflow": info.workflow,
                "step": info.step,
                "tree": info.tree,
                "started_at": info.started_at.to_rfc3339(),
                "worktree": info.worktree.display().to_string(),
            }),
            None => serde_json::Value::Null,
        };

        let mut output = json!({
            "app_name": app_name,
            "environment": {
                "name": resolved_env.name,
                "source": resolved_env.source.to_string(),
            },
            "active_run": active_run_json,
            "steps": steps,
        });

        if let Some(wf) = workflow_json {
            output["workflow"] = wf;
        }

        if let Some(wfs) = workflows_json {
            output["workflows"] = json!(wfs);
        }

        if !requirements.is_empty() {
            output["requirements"] = json!(requirements);
        }

        let json_str = serde_json::to_string_pretty(&output)
            .map_err(|e| anyhow::anyhow!("JSON serialization failed: {e}"))?;
        ui.message(&json_str);

        Ok(CommandResult::success())
    }
}

impl Command for StatusCommand {
    fn execute(&self, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        if self.args.active {
            return self.execute_active_only(ui);
        }

        let mut event_bus = crate::logging::EventBus::new();
        if let Ok(logger) = crate::logging::EventLogger::new(
            crate::logging::default_log_dir(),
            &format!("sess_{}_status", chrono::Utc::now().format("%Y%m%d%H%M%S"),),
            crate::logging::RetentionPolicy::default(),
        ) {
            event_bus.add_consumer(Box::new(logger));
        }
        let start = std::time::Instant::now();

        event_bus.emit(&crate::logging::BivvyEvent::SessionStarted {
            command: "status".to_string(),
            args: vec![],
            version: env!("CARGO_PKG_VERSION").to_string(),
            os: Some(std::env::consts::OS.to_string()),
            working_directory: Some(self.project_root.display().to_string()),
        });

        let config = if let Some(ref override_path) = self.config_override {
            match load_config(&self.project_root, Some(override_path)) {
                Ok(c) => c,
                Err(BivvyError::ConfigNotFound { .. }) => {
                    ui.error("No configuration found. Run 'bivvy init' first.");
                    event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
                        exit_code: 2,
                        duration_ms: start.elapsed().as_millis() as u64,
                    });
                    return Ok(CommandResult::failure(2));
                }
                Err(e) => return Err(e),
            }
        } else if let Some(workflow_name) = self.args.effective_workflow() {
            match load_for_run(&self.project_root, workflow_name) {
                Ok(c) => c,
                Err(BivvyError::ConfigNotFound { .. }) => {
                    ui.error("No configuration found. Run 'bivvy init' first.");
                    event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
                        exit_code: 2,
                        duration_ms: start.elapsed().as_millis() as u64,
                    });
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
                    event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
                        exit_code: 2,
                        duration_ms: start.elapsed().as_millis() as u64,
                    });
                    return Ok(CommandResult::failure(2));
                }
                Err(e) => return Err(e),
            }
        };

        if ui.output_mode() == OutputMode::Normal {
            ui.set_output_mode(config.settings.defaults.output.into());
        }

        let project_id = ProjectId::for_config(&self.project_root, &config)?;

        let (state, _) = StateStore::load(&project_id)?;

        let (resolved_env, env_warnings) = self.resolve_environment(&config);
        for w in &env_warnings {
            ui.warning(w);
        }

        let active_run = inspect_active_run(&self.project_root)?;

        if self.args.json {
            let result =
                self.execute_json(ui, &config, &state, &resolved_env, active_run.as_ref())?;
            event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
                exit_code: result.exit_code,
                duration_ms: start.elapsed().as_millis() as u64,
            });
            return Ok(result);
        }

        let theme = BivvyTheme::new();

        let app_name = config.app_name.as_deref().unwrap_or("Bivvy Setup");
        ui.message(&format!(
            "\n  {} {} {} {}\n",
            theme.header.apply_to("⛺"),
            theme.highlight.apply_to(app_name),
            theme.dim.apply_to("—"),
            theme.dim.apply_to("Status"),
        ));

        ui.message(&format!(
            "  {} {} ({})",
            theme.key.apply_to("Environment:"),
            theme.highlight.apply_to(&resolved_env.name),
            theme.dim.apply_to(resolved_env.source.to_string()),
        ));
        if let Some(ref active) = active_run {
            ui.message(&format!(
                "  {} {} {}",
                theme.key.apply_to("Active run:"),
                StatusKind::Running.styled(&theme),
                format_active_run_summary(active),
            ));
        }
        ui.message("");

        let most_recent_step_run = state.steps.values().filter_map(|s| s.last_run).max();
        if let Some(last_ts) = most_recent_step_run {
            ui.message(&format!(
                "  {} {}",
                theme.key.apply_to("Last activity:"),
                theme.dim.apply_to(format_relative_time(last_ts)),
            ));
            ui.message("");
        }

        if self.args.step.is_none() {
            if let Some(workflow_name) = self.args.effective_workflow() {
                let Some(tree) = build_workflow_tree(&config, workflow_name) else {
                    ui.error(&format!("Unknown workflow: {}", workflow_name));
                    event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
                        exit_code: 1,
                        duration_ms: start.elapsed().as_millis() as u64,
                    });
                    return Ok(CommandResult::failure(1));
                };

                ui.message(&format!(
                    "  {} {}",
                    theme.key.apply_to("Workflow:"),
                    theme.highlight.apply_to(workflow_name),
                ));
                ui.message("");
                ui.message(&format!("  {}", theme.key.apply_to("Steps:")));
                render_status_workflow_items(
                    ui,
                    &theme,
                    &tree.items,
                    &config,
                    &state,
                    &resolved_env,
                    "    ",
                );
            } else {
                ui.message(&format!("  {}", theme.key.apply_to("Steps:")));
                for step_name in config.steps.keys() {
                    render_status_step_line(
                        ui,
                        &theme,
                        step_name,
                        &config,
                        &state,
                        &resolved_env,
                        "    ",
                    );
                }

                if any_workflow_has_includes(&config) {
                    let mut workflow_names: Vec<&String> = config.workflows.keys().collect();
                    workflow_names.sort();
                    ui.message("");
                    ui.message(&format!("  {}", theme.key.apply_to("Workflows:")));
                    for wf_name in workflow_names {
                        let Some(tree) = build_workflow_tree(&config, wf_name) else {
                            continue;
                        };
                        if !tree.has_includes() {
                            continue;
                        }
                        ui.message(&format!("    {}", theme.highlight.apply_to(wf_name)));
                        render_status_workflow_items(
                            ui,
                            &theme,
                            &tree.items,
                            &config,
                            &state,
                            &resolved_env,
                            "      ",
                        );
                    }
                }
            }
        } else if let Some(ref step_name) = self.args.step {
            ui.message(&format!("  {}", theme.key.apply_to("Steps:")));
            if config.steps.contains_key(step_name) {
                render_status_step_line(
                    ui,
                    &theme,
                    step_name,
                    &config,
                    &state,
                    &resolved_env,
                    "    ",
                );
            } else {
                ui.error(&format!("Unknown step: {}", step_name));
                event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
                    exit_code: 1,
                    duration_ms: start.elapsed().as_millis() as u64,
                });
                return Ok(CommandResult::failure(1));
            }
        }

        // Show requirements section
        let all_reqs: HashSet<String> = config
            .steps
            .values()
            .flat_map(|s| s.requires.iter().cloned())
            .collect();

        if !all_reqs.is_empty() {
            ui.message("");
            ui.message(&format!("  {}", theme.key.apply_to("Requirements:")));

            let probe = EnvironmentProbe::run();
            let req_registry = RequirementRegistry::new().with_custom(&config.requirements);
            let mut gap_checker = GapChecker::new(&req_registry, &probe, &self.project_root);

            let mut sorted_reqs: Vec<&str> = all_reqs.iter().map(|s| s.as_str()).collect();
            sorted_reqs.sort();

            for req_name in sorted_reqs {
                let status = gap_checker.check_one(req_name);
                let (icon, desc) = format_requirement_status(&theme, &status);
                ui.message(&format!("    {} {:<20} {}", icon, req_name, desc));
            }
        }

        // Show recommendations
        let never_run: Vec<_> = config
            .steps
            .keys()
            .filter(|s| {
                state
                    .get_step(s)
                    .map(|st| st.status == StepStatus::NeverRun)
                    .unwrap_or(true)
            })
            .cloned()
            .collect();

        let failed: Vec<_> = config
            .steps
            .keys()
            .filter(|s| {
                state
                    .get_step(s)
                    .map(|st| st.status == StepStatus::Failed)
                    .unwrap_or(false)
            })
            .cloned()
            .collect();

        if !failed.is_empty() {
            ui.message("");
            ui.show_hint(&hints::after_failed_run(&failed));
        } else if !never_run.is_empty() {
            ui.message("");
            if never_run.len() == config.steps.len() {
                ui.show_hint(hints::all_steps_pending());
            } else {
                ui.show_hint(&hints::some_steps_pending(&never_run));
            }
        }

        event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
            exit_code: 0,
            duration_ms: start.elapsed().as_millis() as u64,
        });
        Ok(CommandResult::success())
    }
}

/// Build JSON status for a single step.
fn step_status_json(
    name: &str,
    config: &crate::config::BivvyConfig,
    state: &StateStore,
    resolved_env: &ResolvedEnvironment,
) -> serde_json::Value {
    let step_config = config.steps.get(name);
    let skipped = step_config
        .map(|s| {
            !s.scoping.only_environments.is_empty()
                && !s
                    .scoping
                    .only_environments
                    .iter()
                    .any(|e| e == &resolved_env.name)
        })
        .unwrap_or(false);

    if skipped {
        return json!({
            "name": name,
            "status": "skipped",
            "reason": format!("skipped in {}", resolved_env.name),
        });
    }

    let step_state = state.get_step(name);
    let status = step_state.map(|s| s.status).unwrap_or(StepStatus::NeverRun);
    let status_str = match status {
        StepStatus::Success => "success",
        StepStatus::Failed => "failed",
        StepStatus::Skipped => "skipped",
        StepStatus::Cancelled => "cancelled",
        StepStatus::NeverRun => "pending",
    };

    let mut obj = json!({
        "name": name,
        "status": status_str,
    });

    if let Some(ss) = step_state {
        if let Some(ts) = ss.last_run {
            obj["last_run"] = json!(ts.to_rfc3339());
        }
        if let Some(ms) = ss.duration_ms {
            obj["duration_ms"] = json!(ms);
        }
        if let Some(ref err) = ss.error {
            obj["error"] = json!(err);
        }
    }

    obj
}

/// Build nested JSON status for a workflow tree node.
fn workflow_tree_status_json(
    node: &WorkflowTreeNode,
    config: &crate::config::BivvyConfig,
    state: &StateStore,
    resolved_env: &ResolvedEnvironment,
    is_root: bool,
) -> serde_json::Value {
    let entries: Vec<serde_json::Value> = node
        .items
        .iter()
        .map(|item| match item {
            WorkflowTreeItem::Step(step_name) => {
                step_status_json(step_name, config, state, resolved_env)
            }
            WorkflowTreeItem::IncludedWorkflow(child) => {
                workflow_tree_status_json(child, config, state, resolved_env, false)
            }
        })
        .collect();

    let mut obj = if is_root {
        json!({
            "name": node.name,
            "steps": entries,
        })
    } else {
        json!({
            "workflow": node.name,
            "steps": entries,
        })
    };

    if let Some(ref desc) = node.description {
        obj["description"] = json!(desc);
    }
    if node.unknown {
        obj["unknown"] = json!(true);
    }
    if node.cycle {
        obj["cycle"] = json!(true);
    }

    obj
}

/// Render a single step status row at the given indentation.
fn render_status_step_line(
    ui: &mut dyn UserInterface,
    theme: &BivvyTheme,
    step_name: &str,
    config: &crate::config::BivvyConfig,
    state: &StateStore,
    resolved_env: &ResolvedEnvironment,
    indent: &str,
) {
    let step_config = config.steps.get(step_name);
    let skipped = step_config
        .map(|s| {
            !s.scoping.only_environments.is_empty()
                && !s
                    .scoping
                    .only_environments
                    .iter()
                    .any(|e| e == &resolved_env.name)
        })
        .unwrap_or(false);

    if skipped {
        ui.message(&format!(
            "{}{} {:<20} {}",
            indent,
            theme.dim.apply_to("⊘"),
            step_name,
            theme
                .dim
                .apply_to(format!("(skipped in {})", resolved_env.name)),
        ));
        return;
    }

    let step_state = state.get_step(step_name);
    let status = step_state.map(|s| s.status).unwrap_or(StepStatus::NeverRun);
    let kind = StatusKind::from(status);

    let right_side = step_state
        .and_then(|s| {
            if status == StepStatus::NeverRun {
                return None;
            }
            if let Some(ms) = s.duration_ms {
                let d = Duration::from_millis(ms);
                Some(
                    theme
                        .duration
                        .apply_to(crate::ui::format_duration(d))
                        .to_string(),
                )
            } else {
                s.last_run
                    .map(|ts| theme.dim.apply_to(format_relative_time(ts)).to_string())
            }
        })
        .unwrap_or_default();

    ui.message(&format!(
        "{}{} {:<20} {}",
        indent,
        kind.styled(theme),
        step_name,
        right_side,
    ));
}

/// Recursively render nested workflow items and step statuses.
fn render_status_workflow_items(
    ui: &mut dyn UserInterface,
    theme: &BivvyTheme,
    items: &[WorkflowTreeItem],
    config: &crate::config::BivvyConfig,
    state: &StateStore,
    resolved_env: &ResolvedEnvironment,
    indent: &str,
) {
    let child_indent = format!("{}  ", indent);
    for item in items {
        match item {
            WorkflowTreeItem::Step(step_name) => {
                render_status_step_line(ui, theme, step_name, config, state, resolved_env, indent);
            }
            WorkflowTreeItem::IncludedWorkflow(node) => {
                let suffix = if node.cycle {
                    format!(" {}", theme.error.apply_to("(cycle)"))
                } else if node.unknown {
                    format!(" {}", theme.error.apply_to("(unknown)"))
                } else {
                    String::new()
                };
                ui.message(&format!(
                    "{}{} {}{}",
                    indent,
                    theme.dim.apply_to("workflow:"),
                    theme.highlight.apply_to(&node.name),
                    suffix,
                ));
                if !node.items.is_empty() {
                    render_status_workflow_items(
                        ui,
                        theme,
                        &node.items,
                        config,
                        state,
                        resolved_env,
                        &child_indent,
                    );
                }
            }
        }
    }
}

/// Convert a requirement status to JSON-friendly strings.
fn json_requirement_status(status: &RequirementStatus) -> (&'static str, Option<String>) {
    match status {
        RequirementStatus::Satisfied => ("satisfied", None),
        RequirementStatus::SystemOnly { warning, .. } => ("warning", Some(warning.clone())),
        RequirementStatus::Inactive {
            manager,
            activation_hint,
            ..
        } => (
            "warning",
            Some(format!("{} not activated ({})", manager, activation_hint)),
        ),
        RequirementStatus::ServiceDown { start_hint, .. } => ("missing", Some(start_hint.clone())),
        RequirementStatus::Missing { install_hint, .. } => (
            "missing",
            install_hint
                .clone()
                .or_else(|| Some("not installed".to_string())),
        ),
        RequirementStatus::Unknown => ("unknown", Some("unknown requirement".to_string())),
    }
}

/// Format a requirement status for display.
fn format_requirement_status(theme: &BivvyTheme, status: &RequirementStatus) -> (String, String) {
    match status {
        RequirementStatus::Satisfied => (
            theme.success.apply_to("✓").to_string(),
            theme.dim.apply_to("available").to_string(),
        ),
        RequirementStatus::SystemOnly { warning, .. } => (
            theme.warning.apply_to("⚠").to_string(),
            theme.warning.apply_to(warning).to_string(),
        ),
        RequirementStatus::Inactive {
            manager,
            activation_hint,
            ..
        } => (
            theme.warning.apply_to("⚠").to_string(),
            theme
                .warning
                .apply_to(format!("{} not activated ({})", manager, activation_hint))
                .to_string(),
        ),
        RequirementStatus::ServiceDown { start_hint, .. } => (
            theme.error.apply_to("✗").to_string(),
            theme.error.apply_to(start_hint).to_string(),
        ),
        RequirementStatus::Missing { install_hint, .. } => {
            let hint = install_hint.as_deref().unwrap_or("not installed");
            (
                theme.error.apply_to("✗").to_string(),
                theme.error.apply_to(hint).to_string(),
            )
        }
        RequirementStatus::Unknown => (
            theme.dim.apply_to("?").to_string(),
            theme.dim.apply_to("unknown requirement").to_string(),
        ),
    }
}

fn format_active_run_summary(info: &RunLockInfo) -> String {
    match info.tree.as_deref() {
        Some(tree) => {
            let short_tree: String = tree.chars().take(12).collect();
            format!(
                "step '{}' in workflow '{}' (pid {}, tree {})",
                info.step, info.workflow, info.pid, short_tree
            )
        }
        None => format!(
            "step '{}' in workflow '{}' (pid {})",
            info.step, info.workflow, info.pid
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{MockUI, UiState};
    use std::fs;
    use tempfile::TempDir;

    fn setup_project(config: &str) -> TempDir {
        let temp = TempDir::new().unwrap();
        let bivvy_dir = temp.path().join(".bivvy");
        fs::create_dir_all(&bivvy_dir).unwrap();
        fs::write(bivvy_dir.join("config.yml"), config).unwrap();
        temp
    }

    #[test]
    fn status_command_creation() {
        let temp = TempDir::new().unwrap();
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);

        assert_eq!(cmd.project_root(), temp.path());
    }

    #[test]
    fn status_no_config() {
        let temp = TempDir::new().unwrap();
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(!result.success);
        assert_eq!(result.exit_code, 2);
    }

    #[test]
    fn status_with_config() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn status_applies_config_default_output() {
        let config = r#"
app_name: Test
settings:
  defaults:
    output: quiet
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert_eq!(ui.output_mode(), crate::ui::OutputMode::Quiet);
    }

    #[test]
    fn status_shows_pending_for_never_run_steps() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        // Never-run steps should show ◌ icon (pending)
        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("◌") && m.contains("hello")));
        // Should NOT use warning for pending steps
        assert!(!ui.warnings().iter().any(|m| m.contains("hello")));
    }

    #[test]
    fn status_shows_header_with_app_name() {
        let config = r#"
app_name: MyApp
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        // Should show app name in header
        assert!(ui.messages().iter().any(|m| m.contains("MyApp")));
        // Should show ⛺ tent icon
        assert!(ui.messages().iter().any(|m| m.contains("⛺")));
        // Should show "Status" label
        assert!(ui.messages().iter().any(|m| m.contains("Status")));
    }

    #[test]
    fn status_shows_hint_for_all_pending() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
  world:
    command: echo world
workflows:
  default:
    steps: [hello, world]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        // All steps pending → hint to run setup
        assert!(ui.hints().iter().any(|m| m.contains("bivvy run")));
    }

    #[test]
    fn status_shows_steps_label() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("Steps:")));
    }

    #[test]
    fn status_shows_requirements_section_when_requires_present() {
        let config = r#"
app_name: Test
steps:
  install_deps:
    command: bundle install
    requires:
      - ruby
workflows:
  default:
    steps: [install_deps]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        // Should show Requirements label
        assert!(ui.messages().iter().any(|m| m.contains("Requirements:")));
        // Should show ruby requirement with some status
        assert!(ui.messages().iter().any(|m| m.contains("ruby")));
    }

    #[test]
    fn status_no_requirements_section_when_no_requires() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        // Should NOT show Requirements label
        assert!(!ui.messages().iter().any(|m| m.contains("Requirements:")));
    }

    #[test]
    fn status_requirements_deduplicates() {
        let config = r#"
app_name: Test
steps:
  step_a:
    command: echo a
    requires:
      - node
  step_b:
    command: echo b
    requires:
      - node
workflows:
  default:
    steps: [step_a, step_b]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        // "node" should appear only once in the requirements section
        let node_count = ui
            .messages()
            .iter()
            .filter(|m| m.contains("node") && !m.contains("Steps:") && !m.contains("⛺"))
            .count();
        assert_eq!(node_count, 1, "node should appear exactly once");
    }

    #[test]
    fn status_shows_environment_info() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = StatusArgs::default();
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        // Should show Environment label
        assert!(ui.messages().iter().any(|m| m.contains("Environment:")));
        // The resolved name depends on where the test runs:
        // "ci" in CI (auto-detected), "development" locally (fallback)
        let has_env_name = ui
            .messages()
            .iter()
            .any(|m| m.contains("development") || m.contains("ci"));
        assert!(has_env_name, "Should show resolved environment name");
    }

    #[test]
    fn status_shows_environment_from_env_flag() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = StatusArgs {
            env: Some("staging".to_string()),
            ..Default::default()
        };
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("staging")));
    }

    #[test]
    fn format_requirement_status_satisfied() {
        let theme = BivvyTheme::new();
        let (icon, desc) = format_requirement_status(&theme, &RequirementStatus::Satisfied);
        assert!(icon.contains("✓"));
        assert!(desc.contains("available"));
    }

    #[test]
    fn format_requirement_status_missing() {
        let theme = BivvyTheme::new();
        let status = RequirementStatus::Missing {
            install_template: None,
            install_hint: Some("Install via mise".to_string()),
        };
        let (icon, desc) = format_requirement_status(&theme, &status);
        assert!(icon.contains("✗"));
        assert!(desc.contains("Install via mise"));
    }

    #[test]
    fn format_requirement_status_unknown() {
        let theme = BivvyTheme::new();
        let (icon, desc) = format_requirement_status(&theme, &RequirementStatus::Unknown);
        assert!(icon.contains("?"));
        assert!(desc.contains("unknown requirement"));
    }

    #[test]
    fn status_shows_skipped_steps_for_environment() {
        let config = r#"
app_name: Test
steps:
  dev_only:
    command: echo dev
    only_environments:
      - development
  always_run:
    command: echo always
workflows:
  default:
    steps: [dev_only, always_run]
"#;
        let temp = setup_project(config);
        let args = StatusArgs {
            env: Some("ci".to_string()),
            ..Default::default()
        };
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        // dev_only should show as skipped in ci
        assert!(
            ui.messages()
                .iter()
                .any(|m| m.contains("dev_only") && m.contains("skipped in ci")),
            "Expected 'dev_only' to be shown as 'skipped in ci', messages: {:?}",
            ui.messages()
        );
        // always_run should show normally (no only_environments = runs in all)
        assert!(
            ui.messages()
                .iter()
                .any(|m| m.contains("always_run") && !m.contains("skipped")),
            "Expected 'always_run' to show without skipped, messages: {:?}",
            ui.messages()
        );
    }

    #[test]
    fn status_no_skipped_when_environment_matches() {
        let config = r#"
app_name: Test
steps:
  ci_step:
    command: echo ci
    only_environments:
      - ci
workflows:
  default:
    steps: [ci_step]
"#;
        let temp = setup_project(config);
        let args = StatusArgs {
            env: Some("ci".to_string()),
            ..Default::default()
        };
        let cmd = StatusCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        // ci_step should show normally (pending icon), not skipped
        assert!(
            ui.messages()
                .iter()
                .any(|m| m.contains("ci_step") && m.contains("◌")),
            "Expected 'ci_step' to show as pending, messages: {:?}",
            ui.messages()
        );
        assert!(
            !ui.messages()
                .iter()
                .any(|m| m.contains("ci_step") && m.contains("skipped")),
            "Expected 'ci_step' NOT to be skipped, messages: {:?}",
            ui.messages()
        );
    }

    #[test]
    fn status_shows_nested_workflows_human_and_json() {
        let config = r#"
app_name: Gate
steps:
  fmt:
    command: cargo fmt --check
  test-core:
    command: cargo test -p core
  lint:
    command: cargo clippy
workflows:
  rust-tests:
    steps: [test-core]
  commit-gate:
    steps:
      - fmt
      - workflow: rust-tests
      - lint
"#;
        let temp = setup_project(config);

        // Bare status shows Workflows section with nesting
        let mut ui = MockUI::new();
        let cmd = StatusCommand::new(temp.path(), StatusArgs::default());
        assert!(cmd.execute(&mut ui).unwrap().success);
        let text = ui.messages().join("\n");
        assert!(text.contains("Workflows:"), "got:\n{text}");
        assert!(text.contains("commit-gate"), "got:\n{text}");
        assert!(
            text.contains("workflow:") && text.contains("rust-tests"),
            "got:\n{text}"
        );

        // Targeted workflow status shows Workflow header and nested Steps
        let mut target_ui = MockUI::new();
        let target_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                workflow: Some("commit-gate".to_string()),
                ..Default::default()
            },
        );
        assert!(target_cmd.execute(&mut target_ui).unwrap().success);
        let target_text = target_ui.messages().join("\n");
        assert!(target_text.contains("Workflow:") && target_text.contains("commit-gate"));
        assert!(target_text.contains("rust-tests"));
        assert!(target_text.contains("test-core"));

        // Bare status --json includes workflows array with nesting
        let mut json_ui = MockUI::new();
        let json_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                json: true,
                ..Default::default()
            },
        );
        assert!(json_cmd.execute(&mut json_ui).unwrap().success);
        let parsed: serde_json::Value =
            serde_json::from_str(&json_ui.messages().join("\n")).unwrap();
        let workflows = parsed["workflows"].as_array().unwrap();
        let gate = workflows
            .iter()
            .find(|w| w["name"] == "commit-gate")
            .unwrap();
        assert_eq!(gate["steps"][0]["name"], "fmt");
        assert_eq!(gate["steps"][1]["workflow"], "rust-tests");
        assert_eq!(gate["steps"][1]["steps"][0]["name"], "test-core");
        assert_eq!(gate["steps"][2]["name"], "lint");

        // Targeted status <workflow> --json includes workflow tree
        let mut target_json_ui = MockUI::new();
        let target_json_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                workflow: Some("commit-gate".to_string()),
                json: true,
                ..Default::default()
            },
        );
        assert!(
            target_json_cmd
                .execute(&mut target_json_ui)
                .unwrap()
                .success
        );
        let target_parsed: serde_json::Value =
            serde_json::from_str(&target_json_ui.messages().join("\n")).unwrap();
        assert_eq!(target_parsed["workflow"]["name"], "commit-gate");
        assert_eq!(
            target_parsed["workflow"]["steps"][1]["workflow"],
            "rust-tests"
        );
        assert_eq!(
            target_parsed["workflow"]["steps"][1]["steps"][0]["name"],
            "test-core"
        );
    }

    #[test]
    fn status_active_reports_inactive_and_active_runs_in_json_and_human() {
        let temp = TempDir::new().unwrap();

        let mut inactive_ui = MockUI::new();
        let inactive_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                active: true,
                json: true,
                ..Default::default()
            },
        );
        assert!(inactive_cmd.execute(&mut inactive_ui).unwrap().success);
        let inactive_json: serde_json::Value =
            serde_json::from_str(&inactive_ui.messages().join("\n")).unwrap();
        assert_eq!(inactive_json["active"], false);

        let _guard =
            crate::runner::RunLockGuard::acquire(temp.path(), "commit-check", "test-suite", None)
                .unwrap();

        let mut active_json_ui = MockUI::new();
        let active_json_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                active: true,
                json: true,
                ..Default::default()
            },
        );
        assert!(
            active_json_cmd
                .execute(&mut active_json_ui)
                .unwrap()
                .success
        );
        let active_json: serde_json::Value =
            serde_json::from_str(&active_json_ui.messages().join("\n")).unwrap();
        assert_eq!(active_json["active"], true);
        assert_eq!(active_json["workflow"], "commit-check");
        assert_eq!(active_json["step"], "test-suite");
        assert_eq!(active_json["pid"], std::process::id());

        let mut mismatch_ui = MockUI::new();
        let mismatch_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                active: true,
                json: true,
                workflow_flag: Some("other".to_string()),
                ..Default::default()
            },
        );
        assert!(mismatch_cmd.execute(&mut mismatch_ui).unwrap().success);
        let mismatch_json: serde_json::Value =
            serde_json::from_str(&mismatch_ui.messages().join("\n")).unwrap();
        assert_eq!(mismatch_json["active"], false);

        let mut active_human_ui = MockUI::new();
        let active_human_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                active: true,
                ..Default::default()
            },
        );
        assert!(
            active_human_cmd
                .execute(&mut active_human_ui)
                .unwrap()
                .success
        );
        let text = active_human_ui.messages().join("\n");
        assert_eq!(
            text,
            format!(
                "Active run: step 'test-suite' in workflow 'commit-check' (pid {})",
                std::process::id()
            )
        );
    }

    #[test]
    fn status_full_reports_active_run_and_cancelled_step_status() {
        let config = r#"
app_name: Gate
steps:
  test-suite:
    command: "cargo test"
    run_lock: true
workflows:
  commit-check:
    steps: [test-suite]
"#;
        let temp = setup_project(config);
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        state.record_step_result(
            "test-suite",
            StepStatus::Cancelled,
            std::time::Duration::from_millis(50),
        );
        state.save(&project_id).unwrap();

        let _guard =
            crate::runner::RunLockGuard::acquire(temp.path(), "commit-check", "test-suite", None)
                .unwrap();

        let mut json_ui = MockUI::new();
        let json_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                json: true,
                ..Default::default()
            },
        );
        assert!(json_cmd.execute(&mut json_ui).unwrap().success);
        let parsed: serde_json::Value =
            serde_json::from_str(&json_ui.messages().join("\n")).unwrap();
        assert_eq!(parsed["active_run"]["step"], "test-suite");
        assert_eq!(parsed["steps"][0]["status"], "cancelled");

        let mut human_ui = MockUI::new();
        let human_cmd = StatusCommand::new(temp.path(), StatusArgs::default());
        assert!(human_cmd.execute(&mut human_ui).unwrap().success);
        let text = human_ui.messages().join("\n");
        let stripped = console::strip_ansi_codes(&text);
        let active_line = stripped
            .lines()
            .find(|line| line.contains("Active run:"))
            .expect("expected Active run line in full status output");
        assert_eq!(
            active_line,
            format!(
                "  Active run: {} step 'test-suite' in workflow 'commit-check' (pid {})",
                StatusKind::Running.icon(),
                std::process::id()
            )
        );
    }

    #[test]
    fn status_active_filters_by_step_match_and_mismatch() {
        let temp = TempDir::new().unwrap();
        let _guard =
            crate::runner::RunLockGuard::acquire(temp.path(), "commit-check", "test-suite", None)
                .unwrap();

        let mut match_ui = MockUI::new();
        let match_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                active: true,
                json: true,
                step: Some("test-suite".to_string()),
                ..Default::default()
            },
        );
        assert!(match_cmd.execute(&mut match_ui).unwrap().success);
        let match_json: serde_json::Value =
            serde_json::from_str(&match_ui.messages().join("\n")).unwrap();
        assert_eq!(match_json["active"], true);
        assert_eq!(match_json["step"], "test-suite");
        assert_eq!(match_json["workflow"], "commit-check");

        let mut mismatch_ui = MockUI::new();
        let mismatch_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                active: true,
                json: true,
                step: Some("lint".to_string()),
                ..Default::default()
            },
        );
        assert!(mismatch_cmd.execute(&mut mismatch_ui).unwrap().success);
        let mismatch_json: serde_json::Value =
            serde_json::from_str(&mismatch_ui.messages().join("\n")).unwrap();
        assert_eq!(mismatch_json["active"], false);
    }

    #[test]
    fn status_full_workflow_flag_selects_workflow_and_rejects_unknown() {
        let config = r#"
app_name: Gate
steps:
  test-suite:
    command: "cargo test"
    run_lock: true
workflows:
  commit-check:
    steps: [test-suite]
"#;
        let temp = setup_project(config);

        let mut ok_ui = MockUI::new();
        let ok_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                json: true,
                workflow_flag: Some("commit-check".to_string()),
                ..Default::default()
            },
        );
        assert!(ok_cmd.execute(&mut ok_ui).unwrap().success);
        let ok_json: serde_json::Value =
            serde_json::from_str(&ok_ui.messages().join("\n")).unwrap();
        assert_eq!(ok_json["workflow"]["name"], "commit-check");

        let mut err_ui = MockUI::new();
        let err_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                json: true,
                workflow_flag: Some("nonexistent".to_string()),
                ..Default::default()
            },
        );
        let err_res = err_cmd.execute(&mut err_ui).unwrap();
        assert!(!err_res.success);
        let err_json: serde_json::Value =
            serde_json::from_str(&err_ui.messages().join("\n")).unwrap();
        assert_eq!(err_json["error"], "Unknown workflow: nonexistent");
    }
}
