//! Status command implementation.
//!
//! The `bivvy status` command shows current setup status.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use crate::cli::args::StatusArgs;
use crate::config::{
    any_workflow_has_includes, build_workflow_tree, discover_all_workflow_names, load_config,
    load_for_run, load_for_run_with_trust_and_warnings, load_included_workflow_files,
    load_merged_config_with_trust_and_warnings, load_project_config, BivvyConfig, ExtendsResolver,
    RemoteTrust, WorkflowTreeItem, WorkflowTreeNode,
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
    remote_trust: RemoteTrust,
}

impl StatusCommand {
    /// Create a new status command.
    pub fn new(project_root: &Path, args: StatusArgs) -> Self {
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
        config: &BivvyConfig,
        state: &StateStore,
        resolved_env: &ResolvedEnvironment,
        active_run: Option<&RunLockInfo>,
        scope: &StatusScope,
    ) -> Result<CommandResult> {
        let app_name = config.app_name.as_deref().unwrap_or("Bivvy Setup");
        let scope_steps = scope.ordered_steps();

        let steps: Vec<serde_json::Value> = scope_steps
            .iter()
            .map(|name| step_status_json(name, config, state, resolved_env))
            .collect();

        let workflow_json = match scope {
            StatusScope::Workflow { tree, .. } => Some(workflow_tree_status_json(
                tree,
                config,
                state,
                resolved_env,
                true,
            )),
            _ => None,
        };

        let workflows_json = if self.args.step.is_none()
            && self.args.effective_workflow().is_none()
            && (any_workflow_has_includes(config)
                || matches!(scope, StatusScope::MultipleWorkflows { .. }))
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

        let requirements = self.collect_requirements_json(config, &scope_steps);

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

        if let Some(last_ts) = state.latest_activity() {
            output["last_activity"] = json!(last_ts.to_rfc3339());
        }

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

    fn collect_requirements_json(
        &self,
        config: &BivvyConfig,
        step_names: &[String],
    ) -> Vec<serde_json::Value> {
        let all_reqs = collect_sorted_requirements(config, step_names);
        if all_reqs.is_empty() {
            return Vec::new();
        }

        let probe = EnvironmentProbe::run();
        let req_registry = RequirementRegistry::new().with_custom(&config.requirements);
        let mut gap_checker = GapChecker::new(&req_registry, &probe, &self.project_root);

        all_reqs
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
    }

    fn load_status_config(&self, ui: &mut dyn UserInterface) -> Result<BivvyConfig> {
        let mut load_warnings = Vec::new();
        let loaded = self.load_status_config_collecting(ui, &mut load_warnings);
        if !self.args.json {
            let mut seen = HashSet::new();
            load_warnings.retain(|warning| seen.insert(warning.clone()));
            for warning in &load_warnings {
                ui.warning(warning);
            }
        }
        loaded
    }

    fn load_trusted_for_run(
        &self,
        workflow_name: &str,
        ui: &mut dyn UserInterface,
        load_warnings: &mut Vec<String>,
    ) -> Result<BivvyConfig> {
        let trust = self.status_trust(ui);
        let (config, warnings) = load_for_run_with_trust_and_warnings(
            &self.project_root,
            workflow_name,
            &ExtendsResolver::default(),
            trust.policy(),
            trust.store_path(),
            ui,
        )?;
        load_warnings.extend(warnings);
        Ok(config)
    }

    fn load_trusted_merged(
        &self,
        ui: &mut dyn UserInterface,
        load_warnings: &mut Vec<String>,
    ) -> Result<BivvyConfig> {
        let trust = self.status_trust(ui);
        let (config, warnings) = load_merged_config_with_trust_and_warnings(
            &self.project_root,
            &ExtendsResolver::default(),
            trust.policy(),
            trust.store_path(),
            ui,
        )?;
        load_warnings.extend(warnings);
        Ok(config)
    }

    fn status_trust(&self, ui: &dyn UserInterface) -> RemoteTrust {
        self.remote_trust
            .without_prompt_when(self.args.json || !ui.is_interactive())
    }

    fn load_status_config_collecting(
        &self,
        ui: &mut dyn UserInterface,
        load_warnings: &mut Vec<String>,
    ) -> Result<BivvyConfig> {
        if let Some(ref override_path) = self.config_override {
            return load_config(&self.project_root, Some(override_path));
        }

        if let Some(workflow_name) = self.args.effective_workflow() {
            return self.load_trusted_for_run(workflow_name, ui, load_warnings);
        }

        let phase1 = match load_project_config(&self.project_root) {
            Ok(c) => c,
            Err(BivvyError::ConfigNotFound { .. }) => BivvyConfig::default(),
            Err(e) => return Err(e),
        };
        let (phase1_env, _) = self.resolve_environment(&phase1);
        let default_wf = default_workflow_for_env(&phase1, &phase1_env.name);

        let mut config = self.load_trusted_for_run(&default_wf, ui, load_warnings)?;
        let (merged_env, _) = self.resolve_environment(&config);
        let merged_default_wf = default_workflow_for_env(&config, &merged_env.name);
        if merged_default_wf != default_wf {
            config = self.load_trusted_for_run(&merged_default_wf, ui, load_warnings)?;
        }

        if !config.workflows.contains_key(&merged_default_wf) {
            match self.load_trusted_merged(ui, load_warnings) {
                Ok(merged) => return Ok(merged),
                Err(err) => {
                    tracing::warn!(
                        "Failed to load all split workflow files for status: {}",
                        err
                    );
                }
            }
            load_included_workflow_files(&self.project_root, &mut config)?;
        } else if any_workflow_has_includes(&config) {
            load_missing_included_workflow_files(&self.project_root, &mut config)?;
        }
        Ok(config)
    }

    fn resolve_scope(
        &self,
        config: &BivvyConfig,
        default_wf: &str,
    ) -> std::result::Result<StatusScope, String> {
        if let Some(ref step_name) = self.args.step {
            if !config.steps.contains_key(step_name) {
                return Err(format!("Unknown step: {}", step_name));
            }
            if let Some(workflow_name) = self.args.effective_workflow() {
                let Some(tree) = build_workflow_tree(config, workflow_name) else {
                    return Err(format!("Unknown workflow: {}", workflow_name));
                };
                if !collect_tree_steps(&tree).iter().any(|s| s == step_name) {
                    return Err(format!(
                        "Step '{}' is not in workflow '{}'.",
                        step_name, workflow_name
                    ));
                }
                return Ok(StatusScope::SingleStep {
                    name: step_name.clone(),
                    workflow: Some(workflow_name.to_string()),
                });
            }
            return Ok(StatusScope::SingleStep {
                name: step_name.clone(),
                workflow: None,
            });
        }

        if let Some(workflow_name) = self.args.effective_workflow() {
            let Some(tree) = build_workflow_tree(config, workflow_name) else {
                return Err(format!("Unknown workflow: {}", workflow_name));
            };
            let ordered_steps = collect_tree_steps(&tree);
            return Ok(StatusScope::Workflow {
                name: workflow_name.to_string(),
                tree,
                ordered_steps,
                other_workflows: Vec::new(),
            });
        }

        if let Some(tree) = build_workflow_tree(config, default_wf) {
            let ordered_steps = collect_tree_steps(&tree);
            let other_workflows =
                collect_other_workflow_names(&self.project_root, config, default_wf);
            return Ok(StatusScope::Workflow {
                name: default_wf.to_string(),
                tree,
                ordered_steps,
                other_workflows,
            });
        }

        if config.workflows.len() == 1 {
            let wf_name = config.workflows.keys().next().expect("checked len == 1");
            let tree = build_workflow_tree(config, wf_name).expect("workflow exists");
            let ordered_steps = collect_tree_steps(&tree);
            return Ok(StatusScope::Workflow {
                name: wf_name.clone(),
                tree,
                ordered_steps,
                other_workflows: Vec::new(),
            });
        }

        if config.workflows.len() > 1 {
            let mut wf_names: Vec<String> = config.workflows.keys().cloned().collect();
            wf_names.sort();
            let mut workflows = Vec::new();
            let mut seen_steps: HashSet<String> = HashSet::new();
            let mut all_ordered_steps = Vec::new();

            for wf_name in wf_names {
                if let Some(tree) = build_workflow_tree(config, &wf_name) {
                    let steps = collect_tree_steps(&tree);
                    for s in &steps {
                        if seen_steps.insert(s.clone()) {
                            all_ordered_steps.push(s.clone());
                        }
                    }
                    workflows.push((wf_name, tree, steps));
                }
            }

            let mut unassigned_steps: Vec<String> = config
                .steps
                .keys()
                .filter(|s| !seen_steps.contains(s.as_str()))
                .cloned()
                .collect();
            unassigned_steps.sort();
            all_ordered_steps.extend(unassigned_steps.iter().cloned());

            return Ok(StatusScope::MultipleWorkflows {
                workflows,
                unassigned_steps,
                all_ordered_steps,
            });
        }

        let mut sorted_steps: Vec<String> = config.steps.keys().cloned().collect();
        sorted_steps.sort();
        Ok(StatusScope::AllSteps(sorted_steps))
    }
}

enum StatusScope {
    SingleStep {
        name: String,
        workflow: Option<String>,
    },
    Workflow {
        name: String,
        tree: WorkflowTreeNode,
        ordered_steps: Vec<String>,
        other_workflows: Vec<String>,
    },
    MultipleWorkflows {
        workflows: Vec<(String, WorkflowTreeNode, Vec<String>)>,
        unassigned_steps: Vec<String>,
        all_ordered_steps: Vec<String>,
    },
    AllSteps(Vec<String>),
}

impl StatusScope {
    fn ordered_steps(&self) -> Vec<String> {
        match self {
            Self::SingleStep { name, .. } => vec![name.clone()],
            Self::Workflow { ordered_steps, .. } => ordered_steps.clone(),
            Self::MultipleWorkflows {
                all_ordered_steps, ..
            } => all_ordered_steps.clone(),
            Self::AllSteps(steps) => steps.clone(),
        }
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

        let config = match self.load_status_config(ui) {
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

        let default_wf = default_workflow_for_env(&config, &resolved_env.name);
        let scope = match self.resolve_scope(&config, &default_wf) {
            Ok(s) => s,
            Err(err_msg) => {
                if self.args.json {
                    let err = json!({ "error": err_msg });
                    ui.message(
                        &serde_json::to_string_pretty(&err)
                            .map_err(|e| anyhow::anyhow!("JSON serialization failed: {e}"))?,
                    );
                } else {
                    ui.error(&err_msg);
                }
                event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
                    exit_code: 1,
                    duration_ms: start.elapsed().as_millis() as u64,
                });
                return Ok(CommandResult::failure(1));
            }
        };

        let active_run = inspect_active_run(&self.project_root)?;

        if self.args.json {
            let result = self.execute_json(
                ui,
                &config,
                &state,
                &resolved_env,
                active_run.as_ref(),
                &scope,
            )?;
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

        if let Some(last_ts) = state.latest_activity() {
            ui.message(&format!(
                "  {} {}",
                theme.key.apply_to("Last activity:"),
                theme.dim.apply_to(format_relative_time(last_ts)),
            ));
            ui.message("");
        }

        render_status_scope(
            ui,
            &theme,
            &self.project_root,
            &scope,
            &config,
            &state,
            &resolved_env,
        );

        let scope_steps = scope.ordered_steps();
        render_requirements_section(ui, &theme, &self.project_root, &config, &scope_steps);

        render_recommendations(
            ui,
            &self.project_root,
            &scope,
            &config,
            &state,
            &resolved_env,
            &default_wf,
        );

        event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
            exit_code: 0,
            duration_ms: start.elapsed().as_millis() as u64,
        });
        Ok(CommandResult::success())
    }
}

fn default_workflow_for_env(config: &BivvyConfig, env_name: &str) -> String {
    config
        .settings
        .environment_profiles
        .environments
        .get(env_name)
        .and_then(|env_config| env_config.default_workflow.clone())
        .unwrap_or_else(|| "default".to_string())
}

fn collect_tree_steps(node: &WorkflowTreeNode) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    collect_tree_steps_inner(node, &mut seen, &mut out);
    out
}

fn collect_tree_steps_inner(
    node: &WorkflowTreeNode,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    for item in &node.items {
        match item {
            WorkflowTreeItem::Step(step_name) => {
                if seen.insert(step_name.clone()) {
                    out.push(step_name.clone());
                }
            }
            WorkflowTreeItem::IncludedWorkflow(child) => {
                collect_tree_steps_inner(child, seen, out);
            }
        }
    }
}

fn collect_other_workflow_names(
    project_root: &Path,
    config: &BivvyConfig,
    exclude_workflow: &str,
) -> Vec<String> {
    discover_all_workflow_names(project_root, config)
        .into_iter()
        .filter(|name| name != exclude_workflow)
        .collect()
}

fn is_step_skipped_in_env(
    step_name: &str,
    config: &BivvyConfig,
    resolved_env: &ResolvedEnvironment,
) -> bool {
    config
        .steps
        .get(step_name)
        .map(|s| {
            !s.scoping.only_environments.is_empty()
                && !s
                    .scoping
                    .only_environments
                    .iter()
                    .any(|e| e == &resolved_env.name)
        })
        .unwrap_or(false)
}

fn collect_sorted_requirements(config: &BivvyConfig, step_names: &[String]) -> Vec<String> {
    let reqs: HashSet<String> = step_names
        .iter()
        .filter_map(|name| config.steps.get(name))
        .flat_map(|s| s.requires.iter().cloned())
        .collect();
    let mut sorted: Vec<String> = reqs.into_iter().collect();
    sorted.sort();
    sorted
}

fn load_missing_included_workflow_files(
    project_root: &Path,
    config: &mut BivvyConfig,
) -> Result<()> {
    let mut temp = config.clone();
    load_included_workflow_files(project_root, &mut temp)?;
    for (wf_name, wf_cfg) in temp.workflows {
        config.workflows.entry(wf_name).or_insert(wf_cfg);
    }
    for (step_name, step_cfg) in temp.steps {
        config.steps.entry(step_name).or_insert(step_cfg);
    }
    Ok(())
}

fn render_status_scope(
    ui: &mut dyn UserInterface,
    theme: &BivvyTheme,
    project_root: &Path,
    scope: &StatusScope,
    config: &BivvyConfig,
    state: &StateStore,
    resolved_env: &ResolvedEnvironment,
) {
    match scope {
        StatusScope::SingleStep {
            name: step_name, ..
        } => {
            ui.message(&format!("  {}", theme.key.apply_to("Steps:")));
            render_status_step_line(ui, theme, step_name, config, state, resolved_env, "    ");
        }
        StatusScope::Workflow {
            name,
            tree,
            other_workflows,
            ..
        } => {
            ui.message(&format!(
                "  {} {}",
                theme.key.apply_to("Workflow:"),
                theme.highlight.apply_to(name),
            ));
            ui.message("");
            ui.message(&format!("  {}", theme.key.apply_to("Steps:")));
            render_status_workflow_items(
                ui,
                theme,
                &tree.items,
                config,
                state,
                resolved_env,
                "    ",
            );
            if !other_workflows.is_empty() {
                let mut warnings = Vec::new();
                let summaries: Vec<String> = other_workflows
                    .iter()
                    .map(|wf_name| {
                        format_other_workflow_summary(
                            project_root,
                            wf_name,
                            config,
                            state,
                            resolved_env,
                            &mut warnings,
                        )
                    })
                    .collect();
                ui.message("");
                ui.message(&format!(
                    "  {} {}",
                    theme.key.apply_to("Other workflows:"),
                    theme.dim.apply_to(summaries.join(", ")),
                ));
                for warning in warnings {
                    ui.warning(&warning);
                }
            }
        }
        StatusScope::MultipleWorkflows {
            workflows,
            unassigned_steps,
            ..
        } => {
            ui.message(&format!("  {}", theme.key.apply_to("Workflows:")));
            for (wf_name, tree, _) in workflows {
                ui.message(&format!("    {}", theme.highlight.apply_to(wf_name)));
                render_status_workflow_items(
                    ui,
                    theme,
                    &tree.items,
                    config,
                    state,
                    resolved_env,
                    "      ",
                );
            }
            if !unassigned_steps.is_empty() {
                ui.message("");
                ui.message(&format!("  {}", theme.key.apply_to("Other steps:")));
                for step_name in unassigned_steps {
                    render_status_step_line(
                        ui,
                        theme,
                        step_name,
                        config,
                        state,
                        resolved_env,
                        "    ",
                    );
                }
            }
        }
        StatusScope::AllSteps(steps) => {
            ui.message(&format!("  {}", theme.key.apply_to("Steps:")));
            for step_name in steps {
                render_status_step_line(ui, theme, step_name, config, state, resolved_env, "    ");
            }
        }
    }
}

fn format_other_workflow_summary(
    project_root: &Path,
    wf_name: &str,
    config: &BivvyConfig,
    state: &StateStore,
    resolved_env: &ResolvedEnvironment,
    warnings: &mut Vec<String>,
) -> String {
    let loaded_split: Option<BivvyConfig> = if config.workflows.contains_key(wf_name) {
        None
    } else {
        match load_for_run(project_root, wf_name) {
            Ok(loaded) => Some(loaded),
            Err(err) => {
                let msg = format!(
                    "Failed to load workflow '{}' for status summary: {}",
                    wf_name, err
                );
                tracing::warn!("{msg}");
                warnings.push(msg);
                None
            }
        }
    };
    let effective_config = loaded_split.as_ref().unwrap_or(config);
    let failed_count = build_workflow_tree(effective_config, wf_name)
        .map(|tree| {
            collect_tree_steps(&tree)
                .into_iter()
                .filter(|step| !is_step_skipped_in_env(step, effective_config, resolved_env))
                .filter(|step| {
                    state
                        .get_step(step)
                        .is_some_and(|st| st.status == StepStatus::Failed)
                })
                .count()
        })
        .unwrap_or(0);
    if failed_count > 0 {
        format!("{wf_name} ({failed_count} failed)")
    } else {
        wf_name.to_string()
    }
}

fn render_requirements_section(
    ui: &mut dyn UserInterface,
    theme: &BivvyTheme,
    project_root: &Path,
    config: &BivvyConfig,
    step_names: &[String],
) {
    let sorted_reqs = collect_sorted_requirements(config, step_names);
    if sorted_reqs.is_empty() {
        return;
    }

    ui.message("");
    ui.message(&format!("  {}", theme.key.apply_to("Requirements:")));

    let probe = EnvironmentProbe::run();
    let req_registry = RequirementRegistry::new().with_custom(&config.requirements);
    let mut gap_checker = GapChecker::new(&req_registry, &probe, project_root);

    for req_name in &sorted_reqs {
        let status = gap_checker.check_one(req_name);
        let (icon, desc) = format_requirement_status(theme, &status);
        ui.message(&format!("    {} {:<20} {}", icon, req_name, desc));
    }
}

fn render_recommendations(
    ui: &mut dyn UserInterface,
    project_root: &Path,
    scope: &StatusScope,
    config: &BivvyConfig,
    state: &StateStore,
    resolved_env: &ResolvedEnvironment,
    default_wf: &str,
) {
    match scope {
        StatusScope::Workflow {
            name,
            ordered_steps,
            ..
        } => {
            emit_step_list_hint_for_target(
                ui,
                ordered_steps,
                resolve_workflow_hint_target(name, default_wf),
                config,
                state,
                resolved_env,
            );
        }
        StatusScope::MultipleWorkflows { workflows, .. } => {
            let mut covered_failed: HashSet<String> = HashSet::new();
            let mut emitted_failed = false;

            for (wf_name, _, wf_steps) in workflows {
                let target = resolve_workflow_hint_target(wf_name, default_wf);
                let hint_wf = match target {
                    StepHintWorkflow::Default => None,
                    StepHintWorkflow::Named(ref wf) => Some(wf.as_str()),
                    StepHintWorkflow::Unaddressable => continue,
                };
                let wf_failed: Vec<String> = wf_steps
                    .iter()
                    .filter(|s| !is_step_skipped_in_env(s, config, resolved_env))
                    .filter(|s| {
                        state
                            .get_step(s)
                            .is_some_and(|st| st.status == StepStatus::Failed)
                    })
                    .filter(|s| !covered_failed.contains(s.as_str()))
                    .cloned()
                    .collect();
                if !wf_failed.is_empty() {
                    if !emitted_failed {
                        ui.message("");
                        emitted_failed = true;
                    }
                    for s in &wf_failed {
                        covered_failed.insert(s.clone());
                    }
                    ui.show_hint(&hints::after_failed_run_for_workflow(hint_wf, &wf_failed));
                }
            }

            if !emitted_failed {
                if let Some((wf_name, _, wf_steps)) =
                    workflows.iter().find(|(wf_name, _, steps)| {
                        !matches!(
                            resolve_workflow_hint_target(wf_name, default_wf),
                            StepHintWorkflow::Unaddressable
                        ) && steps.iter().any(|s| {
                            !is_step_skipped_in_env(s, config, resolved_env)
                                && state
                                    .get_step(s)
                                    .map(|st| st.status == StepStatus::NeverRun)
                                    .unwrap_or(true)
                        })
                    })
                {
                    emit_step_list_hint_for_target(
                        ui,
                        wf_steps,
                        resolve_workflow_hint_target(wf_name, default_wf),
                        config,
                        state,
                        resolved_env,
                    );
                }
            }
        }
        StatusScope::SingleStep {
            name: step_name,
            workflow,
        } => {
            let hint_target = match workflow.as_deref() {
                Some(wf) => resolve_workflow_hint_target(wf, default_wf),
                None => find_owning_workflow_for_hint(project_root, step_name, config, default_wf),
            };
            emit_step_list_hint_for_target(
                ui,
                std::slice::from_ref(step_name),
                hint_target,
                config,
                state,
                resolved_env,
            );
        }
        StatusScope::AllSteps(steps) => {
            emit_step_list_hint(ui, steps, None, config, state, resolved_env);
        }
    }
}

fn emit_step_list_hint_for_target(
    ui: &mut dyn UserInterface,
    ordered_steps: &[String],
    target: StepHintWorkflow,
    config: &BivvyConfig,
    state: &StateStore,
    resolved_env: &ResolvedEnvironment,
) {
    match target {
        StepHintWorkflow::Default => {
            emit_step_list_hint(ui, ordered_steps, None, config, state, resolved_env);
        }
        StepHintWorkflow::Named(wf) => {
            emit_step_list_hint(
                ui,
                ordered_steps,
                Some(wf.as_str()),
                config,
                state,
                resolved_env,
            );
        }
        StepHintWorkflow::Unaddressable => {}
    }
}

fn emit_step_list_hint(
    ui: &mut dyn UserInterface,
    ordered_steps: &[String],
    hint_workflow: Option<&str>,
    config: &BivvyConfig,
    state: &StateStore,
    resolved_env: &ResolvedEnvironment,
) {
    let active_steps: Vec<&String> = ordered_steps
        .iter()
        .filter(|s| !is_step_skipped_in_env(s, config, resolved_env))
        .collect();

    let failed: Vec<String> = active_steps
        .iter()
        .filter(|s| {
            state
                .get_step(s)
                .is_some_and(|st| st.status == StepStatus::Failed)
        })
        .map(|s| (*s).clone())
        .collect();

    if !failed.is_empty() {
        ui.message("");
        ui.show_hint(&hints::after_failed_run_for_workflow(
            hint_workflow,
            &failed,
        ));
        return;
    }

    let never_run: Vec<String> = active_steps
        .iter()
        .filter(|s| {
            state
                .get_step(s)
                .map(|st| st.status == StepStatus::NeverRun)
                .unwrap_or(true)
        })
        .map(|s| (*s).clone())
        .collect();

    if !never_run.is_empty() {
        ui.message("");
        if never_run.len() == active_steps.len() {
            ui.show_hint(&hints::all_steps_pending_for_workflow(hint_workflow));
        } else {
            ui.show_hint(&hints::some_steps_pending_for_workflow(
                hint_workflow,
                &never_run,
            ));
        }
    }
}

enum StepHintWorkflow {
    Default,
    Named(String),
    Unaddressable,
}

fn resolve_workflow_hint_target(wf_name: &str, default_wf: &str) -> StepHintWorkflow {
    if wf_name == default_wf {
        StepHintWorkflow::Default
    } else if wf_name == "default" {
        StepHintWorkflow::Unaddressable
    } else {
        StepHintWorkflow::Named(wf_name.to_string())
    }
}

fn find_owning_workflow_for_hint(
    project_root: &Path,
    step_name: &str,
    config: &BivvyConfig,
    default_wf: &str,
) -> StepHintWorkflow {
    if let Some(tree) = build_workflow_tree(config, default_wf) {
        if collect_tree_steps(&tree).iter().any(|s| s == step_name) {
            return StepHintWorkflow::Default;
        }
    }
    let wf_names = discover_all_workflow_names(project_root, config);

    for wf_name in wf_names {
        if wf_name == default_wf || wf_name == "default" {
            continue;
        }
        let loaded_split = if config.workflows.contains_key(&wf_name) {
            None
        } else {
            match load_for_run(project_root, &wf_name) {
                Ok(loaded) => Some(loaded),
                Err(err) => {
                    tracing::warn!(
                        "Failed to load workflow '{}' while resolving hint for step '{}': {}",
                        wf_name,
                        step_name,
                        err
                    );
                    None
                }
            }
        };
        let effective_config = loaded_split.as_ref().unwrap_or(config);
        if let Some(tree) = build_workflow_tree(effective_config, &wf_name) {
            if collect_tree_steps(&tree).iter().any(|s| s == step_name) {
                return StepHintWorkflow::Named(wf_name);
            }
        }
    }
    StepHintWorkflow::Unaddressable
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
        RequirementStatus::NoAccess { hint } => ("warning", Some(hint.clone())),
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
        RequirementStatus::NoAccess { hint } => (
            theme.warning.apply_to("⚠").to_string(),
            theme.warning.apply_to(hint).to_string(),
        ),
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

        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("◌") && m.contains("hello")));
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

        let stripped = console::strip_ansi_codes(&ui.messages().join("\n")).into_owned();
        assert!(stripped.contains("⛺"), "got:\n{stripped}");
        assert!(
            stripped.contains("MyApp \u{2014} Status"),
            "expected 'MyApp — Status' header, got:\n{stripped}"
        );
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

        assert!(ui.messages().iter().any(|m| m.contains("Requirements:")));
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

        assert!(ui.messages().iter().any(|m| m.contains("Environment:")));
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

        assert!(
            ui.messages()
                .iter()
                .any(|m| m.contains("dev_only") && m.contains("skipped in ci")),
            "Expected 'dev_only' to be shown as 'skipped in ci', messages: {:?}",
            ui.messages()
        );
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

    #[test]
    fn status_lists_default_workflow_steps_in_workflow_order_and_marks_other_workflows() {
        let config = r#"
app_name: MultiWf
steps:
  z_step:
    command: "rustc --version"
  a_step:
    command: "rustc --version"
  m_step:
    command: "rustc --version"
  b_step:
    command: "rustc --version"
  c_step:
    command: "rustc --version"
  lint-check:
    command: "rustc --version"
  build-check:
    command: "rustc --version"
  release-build:
    command: "rustc --version"
workflows:
  default:
    steps: [z_step, a_step, m_step, b_step, c_step]
  commit:
    steps: [lint-check, build-check, release-build]
"#;
        let temp = setup_project(config);
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        for failed in ["release-build", "lint-check", "build-check"] {
            state.record_step_result(failed, StepStatus::Failed, Duration::from_millis(20));
        }
        state.save(&project_id).unwrap();

        let expected_order = ["z_step", "a_step", "m_step", "b_step", "c_step"];
        for _ in 0..4 {
            let mut ui = MockUI::new();
            let cmd = StatusCommand::new(temp.path(), StatusArgs::default());
            assert!(cmd.execute(&mut ui).unwrap().success);
            let stripped = console::strip_ansi_codes(&ui.messages().join("\n")).into_owned();
            assert!(stripped.contains("Workflow: default"), "got:\n{stripped}");
            assert!(
                stripped.contains("Other workflows: commit (3 failed)"),
                "got:\n{stripped}"
            );

            let positions: Vec<usize> = expected_order
                .iter()
                .map(|name| {
                    stripped
                        .find(name)
                        .unwrap_or_else(|| panic!("missing {name} in:\n{stripped}"))
                })
                .collect();
            for pair in positions.windows(2) {
                assert!(
                    pair[0] < pair[1],
                    "expected stable workflow order, positions={positions:?}\n{stripped}"
                );
            }
            assert!(!stripped.contains("lint-check"), "got:\n{stripped}");
            assert!(
                !ui.hints().iter().any(|h| h.contains("lint-check")),
                "default status must not suggest non-default steps without -w: {:?}",
                ui.hints()
            );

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
            let json_names: Vec<&str> = parsed["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["name"].as_str().unwrap())
                .collect();
            assert_eq!(json_names, expected_order);
            assert_eq!(parsed["workflow"]["name"], "default");
        }
    }

    #[test]
    fn status_for_named_workflow_orders_failed_hint_and_includes_workflow_flag() {
        let config = r#"
app_name: MultiWf
steps:
  setup:
    command: "rustc --version"
  commit-message:
    command: "rustc --version"
  lint-check:
    command: "rustc --version"
  build-check:
    command: "rustc --version"
  release-build:
    command: "rustc --version"
workflows:
  default:
    steps: [setup]
  commit:
    steps: [commit-message, lint-check, build-check, release-build]
"#;
        let temp = setup_project(config);
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        state.record_step_result(
            "commit-message",
            StepStatus::Success,
            Duration::from_millis(5),
        );
        state.record_step_result(
            "release-build",
            StepStatus::Failed,
            Duration::from_millis(20),
        );
        state.record_step_result("lint-check", StepStatus::Failed, Duration::from_millis(10));
        state.record_step_result("build-check", StepStatus::Failed, Duration::from_millis(15));
        state.save(&project_id).unwrap();

        for _ in 0..4 {
            let mut ui = MockUI::new();
            let cmd = StatusCommand::new(
                temp.path(),
                StatusArgs {
                    workflow: Some("commit".to_string()),
                    ..Default::default()
                },
            );
            assert!(cmd.execute(&mut ui).unwrap().success);
            assert!(
                ui.hints().iter().any(|h| {
                    h == "Fix and re-run: `bivvy run -w commit --only=lint-check,build-check,release-build`"
                }),
                "expected workflow-ordered hint with -w commit, got: {:?}",
                ui.hints()
            );
        }
    }

    #[test]
    fn status_single_non_default_workflow_includes_workflow_flag_in_hint() {
        let config = r#"
app_name: Solo
steps:
  check:
    command: "rustc --version"
workflows:
  commit-check:
    steps: [check]
"#;
        let temp = setup_project(config);
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        state.record_step_result("check", StepStatus::Failed, Duration::from_millis(10));
        state.save(&project_id).unwrap();

        let mut ui = MockUI::new();
        let cmd = StatusCommand::new(temp.path(), StatusArgs::default());
        assert!(cmd.execute(&mut ui).unwrap().success);
        let stripped = console::strip_ansi_codes(&ui.messages().join("\n")).into_owned();
        assert!(
            stripped.contains("Workflow: commit-check"),
            "got:\n{stripped}"
        );
        assert!(
            ui.hints()
                .iter()
                .any(|h| h == "Fix and re-run: `bivvy run -w commit-check --only=check`"),
            "got hints: {:?}",
            ui.hints()
        );
    }

    #[test]
    fn status_multiple_workflows_without_default_groups_each_workflow_and_suggests_working_rerun() {
        let config = r#"
app_name: MultiNoDefault
steps:
  step-one:
    command: "rustc --version"
  step-two:
    command: "rustc --version"
  step-three:
    command: "rustc --version"
workflows:
  alpha:
    steps: [step-one]
  beta:
    steps: [step-three, step-two]
"#;
        let temp = setup_project(config);
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        state.record_step_result("step-two", StepStatus::Failed, Duration::from_millis(10));
        state.record_step_result("step-three", StepStatus::Failed, Duration::from_millis(10));
        state.save(&project_id).unwrap();

        let mut ui = MockUI::new();
        let cmd = StatusCommand::new(temp.path(), StatusArgs::default());
        assert!(cmd.execute(&mut ui).unwrap().success);
        let stripped = console::strip_ansi_codes(&ui.messages().join("\n")).into_owned();
        assert!(stripped.contains("Workflows:"), "got:\n{stripped}");
        assert!(stripped.contains("alpha"), "got:\n{stripped}");
        assert!(stripped.contains("beta"), "got:\n{stripped}");
        assert!(
            ui.hints()
                .iter()
                .any(|h| h == "Fix and re-run: `bivvy run -w beta --only=step-three,step-two`"),
            "got hints: {:?}",
            ui.hints()
        );
    }

    #[test]
    fn status_reflects_latest_activity_from_satisfied_step() {
        let config = r#"
app_name: SatTest
steps:
  clippy:
    command: "rustc --version"
workflows:
  default:
    steps: [clippy]
"#;
        let temp = setup_project(config);
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        state.record_step_satisfied("clippy", false);
        state.save(&project_id).unwrap();

        let mut ui = MockUI::new();
        let cmd = StatusCommand::new(temp.path(), StatusArgs::default());
        assert!(cmd.execute(&mut ui).unwrap().success);
        let stripped = console::strip_ansi_codes(&ui.messages().join("\n")).into_owned();
        assert!(stripped.contains("Last activity:"), "got:\n{stripped}");
        assert!(
            stripped
                .lines()
                .any(|l| l.contains("✓") && l.contains("clippy")),
            "expected satisfied clippy to show ✓:\n{stripped}"
        );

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
        assert_eq!(parsed["steps"][0]["status"], "success");
        assert!(parsed["last_activity"].is_string());
    }

    #[test]
    fn status_renders_and_warns_when_split_workflow_file_is_malformed() {
        let config = r#"
app_name: MalformedSplit
steps:
  setup:
    command: "rustc --version"
workflows:
  default:
    steps: [setup]
"#;
        let temp = setup_project(config);
        let workflows_dir = temp.path().join(".bivvy").join("workflows");
        fs::create_dir_all(&workflows_dir).unwrap();
        fs::write(workflows_dir.join("broken.yml"), "steps: [unclosed").unwrap();

        let mut ui = MockUI::new();
        let cmd = StatusCommand::new(temp.path(), StatusArgs::default());
        assert!(cmd.execute(&mut ui).unwrap().success);
        let stripped = console::strip_ansi_codes(&ui.messages().join("\n")).into_owned();
        assert!(stripped.contains("Workflow: default"), "got:\n{stripped}");
        assert!(stripped.contains("setup"), "got:\n{stripped}");
        assert!(
            stripped.contains("Other workflows: broken"),
            "got:\n{stripped}"
        );
        assert!(
            ui.warnings()
                .iter()
                .any(|w| w.contains("broken") && w.contains("Failed to load workflow")),
            "expected warning naming malformed split workflow, got: {:?}",
            ui.warnings()
        );
    }

    #[test]
    fn status_step_flag_hint_uses_owning_workflow_for_inline_split_and_default() {
        let config = r#"
app_name: StepHints
steps:
  default-step:
    command: "rustc --version"
  inline-commit-step:
    command: "rustc --version"
  split-owned-step:
    command: "rustc --version"
workflows:
  default:
    steps: [default-step]
  commit:
    steps: [inline-commit-step]
"#;
        let temp = setup_project(config);
        let workflows_dir = temp.path().join(".bivvy").join("workflows");
        fs::create_dir_all(&workflows_dir).unwrap();
        fs::write(
            workflows_dir.join("release.yml"),
            "workflow:\n  steps: [split-owned-step]\n",
        )
        .unwrap();

        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        for step in ["default-step", "inline-commit-step", "split-owned-step"] {
            state.record_step_result(step, StepStatus::Failed, Duration::from_millis(10));
        }
        state.save(&project_id).unwrap();

        let mut default_ui = MockUI::new();
        let default_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                step: Some("default-step".to_string()),
                ..Default::default()
            },
        );
        assert!(default_cmd.execute(&mut default_ui).unwrap().success);
        assert!(
            default_ui
                .hints()
                .iter()
                .any(|h| h == "Fix and re-run: `bivvy run --only=default-step`"),
            "got hints: {:?}",
            default_ui.hints()
        );

        let mut inline_ui = MockUI::new();
        let inline_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                step: Some("inline-commit-step".to_string()),
                ..Default::default()
            },
        );
        assert!(inline_cmd.execute(&mut inline_ui).unwrap().success);
        assert!(
            inline_ui
                .hints()
                .iter()
                .any(|h| h == "Fix and re-run: `bivvy run -w commit --only=inline-commit-step`"),
            "got hints: {:?}",
            inline_ui.hints()
        );

        let mut split_ui = MockUI::new();
        let split_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                step: Some("split-owned-step".to_string()),
                ..Default::default()
            },
        );
        assert!(split_cmd.execute(&mut split_ui).unwrap().success);
        assert!(
            split_ui
                .hints()
                .iter()
                .any(|h| h == "Fix and re-run: `bivvy run -w release --only=split-owned-step`"),
            "got hints: {:?}",
            split_ui.hints()
        );
    }

    #[test]
    fn status_step_flag_unowned_step_omits_rerun_hint() {
        let config = r#"
app_name: StepHints
steps:
  default-step:
    command: "rustc --version"
  orphan-step:
    command: "rustc --version"
workflows:
  default:
    steps: [default-step]
"#;
        let temp = setup_project(config);
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        state.record_step_result("orphan-step", StepStatus::Failed, Duration::from_millis(10));
        state.save(&project_id).unwrap();

        let mut ui = MockUI::new();
        let cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                step: Some("orphan-step".to_string()),
                ..Default::default()
            },
        );
        assert!(cmd.execute(&mut ui).unwrap().success);
        let rendered = console::strip_ansi_codes(&ui.messages().join("\n")).into_owned();
        assert!(rendered.contains("orphan-step"), "got:\n{rendered}");
        assert!(
            ui.hints().is_empty(),
            "expected no re-run hint for step not in any workflow, got: {:?}",
            ui.hints()
        );
    }

    #[test]
    fn status_step_flag_with_mismatched_workflow_errors_without_hint() {
        let config = r#"
app_name: StepHints
steps:
  default-step:
    command: "rustc --version"
  commit-step:
    command: "rustc --version"
workflows:
  default:
    steps: [default-step]
  commit:
    steps: [commit-step]
"#;
        let temp = setup_project(config);
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        state.record_step_result(
            "default-step",
            StepStatus::Failed,
            Duration::from_millis(10),
        );
        state.record_step_result("commit-step", StepStatus::Failed, Duration::from_millis(10));
        state.save(&project_id).unwrap();

        let mut mismatch_ui = MockUI::new();
        let mismatch_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                workflow_flag: Some("commit".to_string()),
                step: Some("default-step".to_string()),
                ..Default::default()
            },
        );
        let mismatch_res = mismatch_cmd.execute(&mut mismatch_ui).unwrap();
        assert!(!mismatch_res.success);
        assert_eq!(mismatch_res.exit_code, 1);
        assert_eq!(
            mismatch_ui.errors(),
            &["Step 'default-step' is not in workflow 'commit'."]
        );
        assert!(
            mismatch_ui.hints().is_empty(),
            "got hints: {:?}",
            mismatch_ui.hints()
        );

        let mut matching_ui = MockUI::new();
        let matching_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                workflow_flag: Some("commit".to_string()),
                step: Some("commit-step".to_string()),
                ..Default::default()
            },
        );
        assert!(matching_cmd.execute(&mut matching_ui).unwrap().success);
        assert_eq!(
            matching_ui.hints(),
            &["Fix and re-run: `bivvy run -w commit --only=commit-step`"]
        );
    }

    #[test]
    fn status_env_default_workflow_override_hints_target_addressable_workflows() {
        let config = r#"
app_name: EnvOverrideHints
settings:
  environments:
    ci:
      default_workflow: quick
steps:
  default-only:
    command: "rustc --version"
  fast-step:
    command: "rustc --version"
  custom-step:
    command: "rustc --version"
workflows:
  default:
    steps: [default-only]
  quick:
    steps: [fast-step]
  custom:
    steps: [custom-step]
"#;
        let temp = setup_project(config);
        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        for step in ["default-only", "fast-step", "custom-step"] {
            state.record_step_result(step, StepStatus::Failed, Duration::from_millis(10));
        }
        state.save(&project_id).unwrap();

        let mut env_default_ui = MockUI::new();
        let env_default_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                env: Some("ci".to_string()),
                ..Default::default()
            },
        );
        assert!(
            env_default_cmd
                .execute(&mut env_default_ui)
                .unwrap()
                .success
        );
        assert_eq!(
            env_default_ui.hints(),
            &["Fix and re-run: `bivvy run --only=fast-step`"]
        );

        let mut custom_ui = MockUI::new();
        let custom_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                env: Some("ci".to_string()),
                workflow_flag: Some("custom".to_string()),
                ..Default::default()
            },
        );
        assert!(custom_cmd.execute(&mut custom_ui).unwrap().success);
        assert_eq!(
            custom_ui.hints(),
            &["Fix and re-run: `bivvy run -w custom --only=custom-step`"]
        );

        let mut shadowed_default_ui = MockUI::new();
        let shadowed_default_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                env: Some("ci".to_string()),
                workflow: Some("default".to_string()),
                ..Default::default()
            },
        );
        assert!(
            shadowed_default_cmd
                .execute(&mut shadowed_default_ui)
                .unwrap()
                .success
        );
        assert!(
            shadowed_default_ui.hints().is_empty(),
            "expected no hint for shadowed default workflow, got: {:?}",
            shadowed_default_ui.hints()
        );

        let mut shadowed_step_ui = MockUI::new();
        let shadowed_step_cmd = StatusCommand::new(
            temp.path(),
            StatusArgs {
                env: Some("ci".to_string()),
                step: Some("default-only".to_string()),
                ..Default::default()
            },
        );
        assert!(
            shadowed_step_cmd
                .execute(&mut shadowed_step_ui)
                .unwrap()
                .success
        );
        assert!(
            shadowed_step_ui.hints().is_empty(),
            "expected no hint for step owned only by shadowed default workflow, got: {:?}",
            shadowed_step_ui.hints()
        );
    }

    #[test]
    fn status_refuses_untrusted_extends_without_downloading() {
        use httpmock::prelude::*;

        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body("app_name: Base\n");
        });
        let url = server.url("/base.yml");
        let temp = setup_project(&format!(
            "app_name: Test\nextends:\n  - url: {url}\nsteps:\n  hello:\n    command: git status\nworkflows:\n  default:\n    steps: [hello]\n"
        ));
        let trust_dir = TempDir::new().unwrap();
        let trust = crate::config::RemoteTrust::new(
            crate::config::TrustPolicy::Reject,
            trust_dir.path().join("trusted_urls.yml"),
        );
        let cmd = StatusCommand::new(temp.path(), StatusArgs::default()).with_remote_trust(trust);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui);

        assert!(
            matches!(result, Err(BivvyError::UntrustedUrl { url: ref refused, .. }) if *refused == url),
            "expected UntrustedUrl for {url}"
        );
        mock.assert_calls(0);
    }
}
