//! List command implementation.
//!
//! The `bivvy list` command lists steps and workflows.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::cli::args::ListArgs;
use crate::config::{
    build_workflow_tree, load_config, load_merged_config_with_trust_and_warnings,
    load_project_config, load_single_step_file, load_single_workflow_file,
    resolve_extends_with_trust_and_warnings, BivvyConfig, Discovery, ExtendsResolver, RemoteTrust,
    WorkflowStepEntry, WorkflowTreeItem, WorkflowTreeNode,
};
use crate::environment::resolver::ResolvedEnvironment;
use crate::error::{BivvyError, Result};
use crate::ui::theme::BivvyTheme;
use crate::ui::{OutputMode, UserInterface};

use super::dispatcher::{Command, CommandResult};

/// JSON output for the list command.
#[derive(Debug, Serialize)]
struct ListJsonOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    environment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    steps: Option<Vec<StepJsonEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflows: Option<Vec<WorkflowJsonEntry>>,
}

/// A single step in JSON output.
#[derive(Debug, Serialize)]
struct StepJsonEntry {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    depends_on: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    skipped: bool,
}

/// A single workflow in JSON output.
#[derive(Debug, Serialize)]
struct WorkflowJsonEntry {
    name: String,
    steps: Vec<WorkflowStepEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    includes: Vec<IncludedWorkflowJsonEntry>,
}

/// An included workflow node in JSON output, capturing recursive nesting.
#[derive(Debug, Serialize)]
struct IncludedWorkflowJsonEntry {
    name: String,
    steps: Vec<WorkflowStepEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    includes: Vec<IncludedWorkflowJsonEntry>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unknown: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    cycle: bool,
}

fn tree_to_included_json(node: &WorkflowTreeNode) -> IncludedWorkflowJsonEntry {
    let mut steps = Vec::new();
    let mut includes = Vec::new();
    for item in &node.items {
        match item {
            WorkflowTreeItem::Step(name) => steps.push(WorkflowStepEntry::step(name.clone())),
            WorkflowTreeItem::IncludedWorkflow(child) => {
                steps.push(WorkflowStepEntry::workflow(child.name.clone()));
                includes.push(tree_to_included_json(child));
            }
        }
    }
    IncludedWorkflowJsonEntry {
        name: node.name.clone(),
        steps,
        description: node.description.clone(),
        includes,
        unknown: node.unknown,
        cycle: node.cycle,
    }
}

fn build_workflow_json_entry(
    config: &BivvyConfig,
    name: &str,
    workflow: &crate::config::WorkflowConfig,
) -> WorkflowJsonEntry {
    let includes = build_workflow_tree(config, name)
        .map(|tree| {
            tree.items
                .iter()
                .filter_map(|item| match item {
                    WorkflowTreeItem::IncludedWorkflow(child) => Some(tree_to_included_json(child)),
                    WorkflowTreeItem::Step(_) => None,
                })
                .collect()
        })
        .unwrap_or_default();

    WorkflowJsonEntry {
        name: name.to_string(),
        steps: workflow.steps.clone(),
        description: workflow.description.clone(),
        includes,
    }
}

fn format_workflow_summary_entries(steps: &[WorkflowStepEntry]) -> String {
    steps
        .iter()
        .map(|entry| match entry {
            WorkflowStepEntry::Step(name) => name.clone(),
            WorkflowStepEntry::Workflow(inc) => format!("workflow: {}", inc.workflow),
        })
        .collect::<Vec<_>>()
        .join(" → ")
}

fn render_workflow_tree(
    ui: &mut dyn UserInterface,
    theme: &BivvyTheme,
    items: &[WorkflowTreeItem],
    prefix: &str,
) {
    let len = items.len();
    for (idx, item) in items.iter().enumerate() {
        let is_last = idx + 1 == len;
        let connector = if is_last { "└── " } else { "├── " };
        let child_prefix = format!("{}{}", prefix, if is_last { "    " } else { "│   " });

        match item {
            WorkflowTreeItem::Step(step_name) => {
                ui.message(&format!(
                    "{}{}{}",
                    prefix,
                    theme.dim.apply_to(connector),
                    step_name
                ));
            }
            WorkflowTreeItem::IncludedWorkflow(node) => {
                let status_suffix = if node.cycle {
                    format!(" {}", theme.error.apply_to("(cycle)"))
                } else if node.unknown {
                    format!(" {}", theme.error.apply_to("(unknown)"))
                } else {
                    String::new()
                };
                ui.message(&format!(
                    "{}{}{} {}{}",
                    prefix,
                    theme.dim.apply_to(connector),
                    theme.dim.apply_to("workflow:"),
                    theme.highlight.apply_to(&node.name),
                    status_suffix,
                ));
                if !node.items.is_empty() {
                    render_workflow_tree(ui, theme, &node.items, &child_prefix);
                }
            }
        }
    }
}

/// The list command implementation.
pub struct ListCommand {
    project_root: PathBuf,
    args: ListArgs,
    remote_trust: RemoteTrust,
    config_override: Option<PathBuf>,
}

impl ListCommand {
    /// Create a new list command.
    pub fn new(project_root: &Path, args: ListArgs) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            args,
            remote_trust: RemoteTrust::default(),
            config_override: None,
        }
    }

    /// Set how remote `extends:` URLs that are not yet trusted are handled.
    pub fn with_remote_trust(mut self, remote_trust: RemoteTrust) -> Self {
        self.remote_trust = remote_trust;
        self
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
    pub fn args(&self) -> &ListArgs {
        &self.args
    }

    /// Resolve the target environment using the priority chain.
    ///
    /// Returns the resolved environment alongside any detection warnings
    /// (e.g. ambiguous custom rules) the caller should route to the UI.
    fn resolve_environment(
        &self,
        config: &crate::config::BivvyConfig,
    ) -> (ResolvedEnvironment, Vec<String>) {
        ResolvedEnvironment::resolve_from_config(self.args.env.as_deref(), &config.settings)
    }

    /// Build the configuration view to display.
    ///
    /// The selection rules:
    /// * `--all` or `--config` override -> full merged load (with trust checks for extends).
    /// * Positional `<name>` -> that workflow file plus project context.
    /// * Otherwise -> project config + discovery (names from filename
    ///   stems, headers parsed for workflow descriptions).
    fn build_view(&self, ui: &mut dyn UserInterface) -> Result<(BivvyConfig, Vec<String>)> {
        let trust = self
            .remote_trust
            .without_prompt_when(self.args.json || !ui.is_interactive());
        let trust_policy = trust.policy();
        let trust_store_path = trust.store_path();
        let resolver = ExtendsResolver::default();

        if self.config_override.is_some() {
            let loaded = load_config(&self.project_root, self.config_override.as_deref())?;
            if loaded.extends.is_some() {
                return resolve_extends_with_trust_and_warnings(
                    loaded,
                    &resolver,
                    trust_policy,
                    trust_store_path,
                    ui,
                );
            }
            return Ok((loaded, Vec::new()));
        }
        if self.args.all {
            return load_merged_config_with_trust_and_warnings(
                &self.project_root,
                &resolver,
                trust_policy,
                trust_store_path,
                ui,
            );
        }

        let discovery = Discovery::new(&self.project_root);
        let mut cfg = match load_project_config(&self.project_root) {
            Ok(c) => c,
            Err(BivvyError::ConfigNotFound { .. }) => BivvyConfig::default(),
            Err(e) => return Err(e),
        };
        let mut warnings = Vec::new();
        if cfg
            .extends
            .as_ref()
            .is_some_and(|extends| !extends.is_empty())
        {
            let (merged, extends_warnings) = load_merged_config_with_trust_and_warnings(
                &self.project_root,
                &resolver,
                trust_policy,
                trust_store_path,
                ui,
            )?;
            cfg = merged;
            warnings = extends_warnings;
        }

        if let Some(ref name) = self.args.target {
            let project_workflows = std::mem::take(&mut cfg.workflows);
            if let Some(path) = discovery.workflow_path(name) {
                let file = load_single_workflow_file(&path)?;
                let mut workflow = file.workflow.clone();
                if workflow.description.is_none() {
                    workflow.description = file.description.clone();
                }
                cfg.workflows.insert(name.clone(), workflow);
                for (step_name, step) in file.steps {
                    cfg.steps.insert(step_name, step);
                }
                for (var_name, var_def) in file.vars {
                    cfg.vars.insert(var_name, var_def);
                }
            } else if let Some(workflow) = project_workflows.get(name) {
                cfg.workflows.insert(name.clone(), workflow.clone());
            } else {
                return Err(BivvyError::ConfigValidationError {
                    message: format!(
                        "Unknown workflow: {name}. No file found at \
                         .bivvy/workflows/{name}.yml"
                    ),
                });
            }

            let mut queue: Vec<String> = cfg
                .workflows
                .values()
                .flat_map(|w| {
                    w.steps
                        .iter()
                        .filter_map(|e| e.as_workflow().map(String::from))
                })
                .collect();
            let mut seen: HashSet<String> = cfg.workflows.keys().cloned().collect();
            while let Some(inc_name) = queue.pop() {
                if !seen.insert(inc_name.clone()) {
                    continue;
                }
                if let Some(inc_path) = discovery.workflow_path(&inc_name) {
                    let inc_file = load_single_workflow_file(&inc_path)?;
                    let mut inc_wf = inc_file.workflow.clone();
                    if inc_wf.description.is_none() {
                        inc_wf.description = inc_file.description.clone();
                    }
                    for entry in &inc_wf.steps {
                        if let Some(child) = entry.as_workflow() {
                            queue.push(child.to_string());
                        }
                    }
                    cfg.workflows.insert(inc_name, inc_wf);
                    for (s_name, s_cfg) in inc_file.steps {
                        cfg.steps.entry(s_name).or_insert(s_cfg);
                    }
                    for (v_name, v_def) in inc_file.vars {
                        cfg.vars.entry(v_name).or_insert(v_def);
                    }
                } else if let Some(proj_wf) = project_workflows.get(&inc_name) {
                    for entry in &proj_wf.steps {
                        if let Some(child) = entry.as_workflow() {
                            queue.push(child.to_string());
                        }
                    }
                    cfg.workflows.insert(inc_name, proj_wf.clone());
                }
            }
            return Ok((cfg, warnings));
        }

        for path in discovery.step_files() {
            let stem = match path.file_stem().and_then(|s| s.to_str()) {
                Some(s) => s.to_string(),
                None => continue,
            };
            if let Ok(step) = load_single_step_file(&path) {
                cfg.steps.insert(stem, step);
            }
        }

        for name in discovery.workflow_names() {
            if cfg.workflows.contains_key(&name) {
                continue;
            }
            let header = match discovery.workflow_header(&name) {
                Ok(h) => h,
                Err(_) => continue,
            };
            let workflow = crate::config::WorkflowConfig {
                description: header.description,
                steps: header.steps,
                ..Default::default()
            };
            cfg.workflows.insert(name, workflow);
        }

        Ok((cfg, warnings))
    }
}

impl Command for ListCommand {
    fn execute(&self, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        let discovery = Discovery::new(&self.project_root);
        let has_any_project_files = discovery.project_config_path().is_some()
            || !discovery.workflow_files().is_empty()
            || !discovery.step_files().is_empty()
            || self.config_override.is_some();
        if !has_any_project_files {
            ui.error("No configuration found. Run 'bivvy init' first.");
            return Ok(CommandResult::failure(2));
        }

        let (config, load_warnings) = match self.build_view(ui) {
            Ok(loaded) => loaded,
            Err(BivvyError::ConfigNotFound { .. }) => {
                ui.error("No configuration found. Run 'bivvy init' first.");
                return Ok(CommandResult::failure(2));
            }
            Err(BivvyError::ConfigValidationError { message }) => {
                ui.error(&message);
                return Ok(CommandResult::failure(1));
            }
            Err(e) => return Err(e),
        };

        if !self.args.json {
            for warning in &load_warnings {
                ui.warning(warning);
            }
        }

        if ui.output_mode() == OutputMode::Normal {
            ui.set_output_mode(config.settings.defaults.output.into());
        }

        let theme = BivvyTheme::new();

        let (resolved_env, env_warnings) = self.resolve_environment(&config);
        for w in &env_warnings {
            ui.warning(w);
        }
        let env_name = &resolved_env.name;

        if self.args.json {
            let steps = if !self.args.workflows_only {
                let mut entries: Vec<StepJsonEntry> = config
                    .steps
                    .iter()
                    .map(|(name, step)| {
                        let skipped = !step.scoping.only_environments.is_empty()
                            && !step.scoping.only_environments.iter().any(|e| e == env_name);
                        StepJsonEntry {
                            name: name.clone(),
                            template: step.template.clone(),
                            command: step.execution.command.clone(),
                            description: step.description.clone(),
                            title: step.title.clone(),
                            depends_on: step.depends_on.clone(),
                            skipped,
                        }
                    })
                    .collect();
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                Some(entries)
            } else {
                None
            };

            let workflows = if !self.args.steps_only {
                let mut entries: Vec<WorkflowJsonEntry> = config
                    .workflows
                    .iter()
                    .filter(|(name, _)| {
                        self.args
                            .target
                            .as_ref()
                            .is_none_or(|target| *name == target)
                    })
                    .map(|(name, workflow)| build_workflow_json_entry(&config, name, workflow))
                    .collect();
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                Some(entries)
            } else {
                None
            };

            let output = ListJsonOutput {
                environment: Some(env_name.clone()),
                steps,
                workflows,
            };

            let json = serde_json::to_string_pretty(&output).map_err(|e| {
                BivvyError::ConfigValidationError {
                    message: format!("JSON serialization failed: {}", e),
                }
            })?;
            ui.message(&json);
            return Ok(CommandResult::success());
        }

        ui.message(&format!(
            "  {} {} ({})\n",
            theme.key.apply_to("Environment:"),
            theme.highlight.apply_to(env_name),
            theme.dim.apply_to(resolved_env.source.to_string()),
        ));

        if !self.args.workflows_only {
            ui.message(&format!("  {}", theme.key.apply_to("Steps:")));
            let mut step_names: Vec<&String> = config.steps.keys().collect();
            step_names.sort();
            for name in step_names {
                let step = &config.steps[name];
                let skipped = !step.scoping.only_environments.is_empty()
                    && !step.scoping.only_environments.iter().any(|e| e == env_name);

                if skipped {
                    ui.message(&format!(
                        "    {} {}",
                        theme.dim.apply_to(name),
                        theme.dim.apply_to(format!("(skipped in {})", env_name)),
                    ));
                    continue;
                }

                let detail = if let Some(ref template) = step.template {
                    format!(
                        " {}",
                        theme.dim.apply_to(format!("(template: {})", template))
                    )
                } else if let Some(ref cmd) = step.execution.command {
                    format!(
                        " {} {}",
                        theme.dim.apply_to("—"),
                        theme.command.apply_to(cmd)
                    )
                } else {
                    String::new()
                };
                ui.message(&format!("    {}{}", theme.highlight.apply_to(name), detail));

                if let Some(ref desc) = step.description {
                    ui.message(&format!("      {}", theme.dim.apply_to(desc)));
                } else if let Some(ref title) = step.title {
                    ui.message(&format!("      {}", theme.dim.apply_to(title)));
                }

                if !step.depends_on.is_empty() {
                    ui.message(&format!(
                        "      {} {}",
                        theme.dim.apply_to("└── depends on:"),
                        theme.dim.apply_to(step.depends_on.join(", "))
                    ));
                }
            }

            if !self.args.steps_only {
                ui.message("");
            }
        }

        if !self.args.steps_only {
            ui.message(&format!("  {}", theme.key.apply_to("Workflows:")));
            let mut workflow_names: Vec<&String> = config
                .workflows
                .keys()
                .filter(|name| {
                    self.args
                        .target
                        .as_ref()
                        .is_none_or(|target| *name == target)
                })
                .collect();
            workflow_names.sort();

            for name in workflow_names {
                let workflow = &config.workflows[name];
                let arrow_steps = format_workflow_summary_entries(&workflow.steps);
                ui.message(&format!(
                    "    {}{} {}",
                    theme.highlight.apply_to(name),
                    theme.dim.apply_to(":"),
                    theme.dim.apply_to(&arrow_steps),
                ));

                if let Some(ref desc) = workflow.description {
                    ui.message(&format!("      {}", theme.dim.apply_to(desc)));
                }

                if let Some(tree) = build_workflow_tree(&config, name) {
                    if tree.has_includes() {
                        render_workflow_tree(ui, &theme, &tree.items, "      ");
                    }
                }
            }
        }

        Ok(CommandResult::success())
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
    fn list_command_creation() {
        let temp = TempDir::new().unwrap();
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);

        assert_eq!(cmd.project_root(), temp.path());
    }

    #[test]
    fn list_no_config() {
        let temp = TempDir::new().unwrap();
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(!result.success);
        assert_eq!(result.exit_code, 2);
    }

    #[test]
    fn list_with_config() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
  world:
    command: echo world
    depends_on: [hello]
workflows:
  default:
    steps: [hello, world]
"#;
        let temp = setup_project(config);
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn list_applies_config_default_output() {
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
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert_eq!(ui.output_mode(), crate::ui::OutputMode::Quiet);
    }

    #[test]
    fn list_shows_step_command() {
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
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("echo hello")));
    }

    #[test]
    fn list_shows_step_description() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
    description: "Prints a greeting"
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("Prints a greeting")));
    }

    #[test]
    fn list_shows_step_title_when_no_description() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
    title: "Hello Step"
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("Hello Step")));
    }

    #[test]
    fn list_shows_template_instead_of_command() {
        let config = r#"
app_name: Test
steps:
  deps:
    template: yarn-install
workflows:
  default:
    steps: [deps]
"#;
        let temp = setup_project(config);
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("template: yarn-install")));
    }

    #[test]
    fn list_shows_workflow_description() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    description: "Full development setup"
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("Full development setup")));
    }

    #[test]
    fn list_steps_only() {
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
        let args = ListArgs {
            steps_only: true,
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn list_shows_dependency_tree() {
        let config = r#"
app_name: Test
steps:
  install:
    command: npm install
  build:
    command: npm run build
    depends_on: [install]
workflows:
  default:
    steps: [install, build]
"#;
        let temp = setup_project(config);
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("depends on:") && m.contains("install")));
    }

    #[test]
    fn list_shows_environment_info() {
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
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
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
    fn list_shows_environment_from_env_flag() {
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
        let args = ListArgs {
            env: Some("ci".to_string()),
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("ci")));
    }

    #[test]
    fn list_shows_skipped_steps_for_environment() {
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
        let args = ListArgs {
            env: Some("ci".to_string()),
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("dev_only") && m.contains("skipped")));
        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("always_run") && m.contains("echo always")));
    }

    #[test]
    fn list_no_skipped_when_environment_matches() {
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
        let args = ListArgs {
            env: Some("ci".to_string()),
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("ci_step") && m.contains("echo ci")));
        assert!(!ui
            .messages()
            .iter()
            .any(|m| m.contains("ci_step") && m.contains("skipped")));
    }

    #[test]
    fn list_shows_workflow_with_arrows() {
        let config = r#"
app_name: Test
steps:
  install:
    command: npm install
  build:
    command: npm run build
  deploy:
    command: bin/deploy
workflows:
  default:
    steps: [install, build, deploy]
"#;
        let temp = setup_project(config);
        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("→")));
    }

    #[test]
    fn list_json_output() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
    description: "Says hello"
  world:
    command: echo world
    depends_on: [hello]
workflows:
  default:
    description: "Default workflow"
    steps: [hello, world]
"#;
        let temp = setup_project(config);
        let args = ListArgs {
            json: true,
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
        let output = ui.messages().join("\n");
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert!(parsed["environment"].is_string());
        assert!(parsed["steps"].is_array());
        assert!(parsed["workflows"].is_array());
        assert_eq!(parsed["steps"][0]["name"], "hello");
        assert_eq!(parsed["steps"][0]["command"], "echo hello");
        assert_eq!(parsed["steps"][0]["description"], "Says hello");
        assert_eq!(parsed["steps"][1]["name"], "world");
        assert_eq!(parsed["steps"][1]["depends_on"][0], "hello");
        assert_eq!(parsed["workflows"][0]["name"], "default");
        assert_eq!(parsed["workflows"][0]["description"], "Default workflow");
    }

    #[test]
    fn list_json_steps_only() {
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
        let args = ListArgs {
            json: true,
            steps_only: true,
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
        let output = ui.messages().join("\n");
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert!(parsed["steps"].is_array());
        assert!(parsed.get("workflows").is_none());
    }

    #[test]
    fn list_json_workflows_only() {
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
        let args = ListArgs {
            json: true,
            workflows_only: true,
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
        let output = ui.messages().join("\n");
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert!(parsed.get("steps").is_none());
        assert!(parsed["workflows"].is_array());
    }

    #[test]
    fn list_default_uses_discovery_for_workflow_files() {
        let temp = setup_project("app_name: Test\n");
        let workflows_dir = temp.path().join(".bivvy").join("workflows");
        fs::create_dir_all(&workflows_dir).unwrap();
        fs::write(
            workflows_dir.join("ci.yml"),
            "description: CI pipeline\nsteps: [foo]\n",
        )
        .unwrap();

        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();
        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("ci")));
        assert!(ui.messages().iter().any(|m| m.contains("CI pipeline")));
    }

    #[test]
    fn list_default_does_not_fail_on_broken_sibling_workflow() {
        let temp = setup_project("app_name: Test\n");
        let workflows_dir = temp.path().join(".bivvy").join("workflows");
        fs::create_dir_all(&workflows_dir).unwrap();
        fs::write(workflows_dir.join("ok.yml"), "steps: []\n").unwrap();
        fs::write(
            workflows_dir.join("broken.yml"),
            "this: is: not: valid: yaml: at all",
        )
        .unwrap();

        let args = ListArgs::default();
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();
        let result = cmd.execute(&mut ui).unwrap();
        assert!(result.success);
    }

    #[test]
    fn list_target_loads_single_workflow_file() {
        let temp = setup_project("app_name: Test\n");
        let workflows_dir = temp.path().join(".bivvy").join("workflows");
        fs::create_dir_all(&workflows_dir).unwrap();
        fs::write(
            workflows_dir.join("greet.yml"),
            r#"
description: "Greet"
steps:
  hello:
    command: echo hello
workflow:
  steps:
    - hello
"#,
        )
        .unwrap();

        let args = ListArgs {
            target: Some("greet".to_string()),
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();
        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("greet")));
        assert!(ui.messages().iter().any(|m| m.contains("hello")));
    }

    #[test]
    fn list_unknown_target_errors() {
        let temp = setup_project("app_name: Test\n");
        let args = ListArgs {
            target: Some("missing".to_string()),
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();
        let result = cmd.execute(&mut ui).unwrap();
        assert!(!result.success);
    }

    #[test]
    fn list_all_uses_full_merge() {
        let temp = setup_project(
            r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#,
        );
        let args = ListArgs {
            all: true,
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();
        let result = cmd.execute(&mut ui).unwrap();
        assert!(result.success);
        assert!(ui.messages().iter().any(|m| m.contains("hello")));
    }

    #[test]
    fn list_json_skipped_step() {
        let config = r#"
app_name: Test
steps:
  dev_only:
    command: echo dev
    only_environments:
      - development
workflows:
  default:
    steps: [dev_only]
"#;
        let temp = setup_project(config);
        let args = ListArgs {
            json: true,
            env: Some("ci".to_string()),
            ..Default::default()
        };
        let cmd = ListCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
        let output = ui.messages().join("\n");
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(parsed["steps"][0]["skipped"], true);
    }

    #[test]
    fn list_shows_nested_included_workflows_human_and_json() {
        let config = r#"
app_name: Gate
steps:
  fmt:
    command: cargo fmt --check
  build:
    command: cargo build
  test-core:
    command: cargo test -p core
  lint:
    command: cargo clippy
workflows:
  common:
    steps: [build]
  rust-tests:
    description: "Crate tests"
    steps:
      - workflow: common
      - test-core
  commit-gate:
    description: "Commit gate"
    steps:
      - fmt
      - workflow: rust-tests
      - lint
"#;
        let temp = setup_project(config);

        let mut ui = MockUI::new();
        let cmd = ListCommand::new(temp.path(), ListArgs::default());
        assert!(cmd.execute(&mut ui).unwrap().success);
        let text = ui.messages().join("\n");
        assert!(text.contains("workflow: rust-tests"), "got:\n{text}");
        assert!(text.contains("workflow: common"), "got:\n{text}");
        assert!(text.contains("test-core"), "got:\n{text}");

        let mut json_ui = MockUI::new();
        let json_cmd = ListCommand::new(
            temp.path(),
            ListArgs {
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
        assert_eq!(gate["steps"][0], "fmt");
        assert_eq!(gate["steps"][1]["workflow"], "rust-tests");
        assert_eq!(gate["steps"][2], "lint");
        assert_eq!(gate["includes"][0]["name"], "rust-tests");
        assert_eq!(gate["includes"][0]["includes"][0]["name"], "common");
        assert_eq!(gate["includes"][0]["includes"][0]["steps"][0], "build");

        let common = workflows.iter().find(|w| w["name"] == "common").unwrap();
        assert!(common.get("includes").is_none());
    }

    #[test]
    fn list_refuses_untrusted_extends_without_downloading() {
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
        let cmd = ListCommand::new(temp.path(), ListArgs::default()).with_remote_trust(trust);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui);

        assert!(
            matches!(result, Err(BivvyError::UntrustedUrl { url: ref refused, .. }) if *refused == url),
            "expected UntrustedUrl for {url}"
        );
        mock.assert_calls(0);
    }

    #[test]
    fn list_human_output_sorts_steps_alphabetically() {
        let config = r#"
app_name: SortListTest
steps:
  zebra:
    command: git --version
  alpha:
    command: cargo --version
  middle:
    command: rustc --version
workflows:
  default:
    steps: [zebra, alpha, middle]
"#;
        let temp = setup_project(config);
        let cmd = ListCommand::new(temp.path(), ListArgs::default());
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();
        assert!(result.success);

        let output = ui.messages().join("\n");
        let alpha_pos = output.find("    alpha").expect("missing alpha");
        let middle_pos = output.find("    middle").expect("missing middle");
        let zebra_pos = output.find("    zebra").expect("missing zebra");
        assert!(
            alpha_pos < middle_pos && middle_pos < zebra_pos,
            "steps should be sorted alphabetically in human output:\n{output}"
        );
    }
}
