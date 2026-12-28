//! Run command implementation.
//!
//! The `bivvy run` command executes setup workflows.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::cli::args::RunArgs;
use crate::cli::{exit_code_for_workflow, EXIT_CONFIG_ERROR, EXIT_STEP_BLOCKED, EXIT_SUCCESS};
#[cfg(test)]
use crate::config::load_merged_config;
use crate::config::{
    collect_remote_source_issues, discover_all_workflow_names, evaluate_vars,
    load_for_run_unresolved, load_for_steps_unresolved, load_project_config,
    resolve_extends_with_trust_and_warnings, resolve_step_list, ConfigPaths, Discovery,
    ExtendsResolver, InterpolationContext, MaterializedScripts, RemoteTrust, RemoteUrlKind,
    ScriptResolver, TrustSession,
};
use crate::environment::resolver::ResolvedEnvironment;
use crate::error::{BivvyError, Result};
use crate::registry::template::TemplateSource;
use crate::registry::Registry;
use crate::requirements::checker::GapChecker;
use crate::requirements::install_command::installs_known_tool;
use crate::requirements::install_environment::{context_for, InstallEnvironment};
use crate::requirements::probe::EnvironmentProbe;
use crate::requirements::registry::{Platform, RequirementRegistry};
use crate::runner::display::{
    NonInteractiveWorkflowDisplay, RunHeader, RunSummary, SilentRunUI, SilentWorkflowDisplay,
    StepSummary, TerminalWorkflowDisplay, WorkflowDisplay,
};
use crate::runner::json_report::{
    compute_config_hash, JsonErrorReport, RunJsonReport, RunJsonStatus, RunReportMetadata,
};
use crate::runner::required_steps::RepeatedFlags;
use crate::runner::result_reuse::SharedResults;
use crate::runner::{
    capture_starting_tree, NeededStep, RunChannels, RunContext, RunInputs, RunOptions,
    SkipBehavior, WorkflowRunner,
};
use crate::session::SessionId;
use crate::state::{ProjectId, StateStore, StepResultStore};
use crate::steps::template_defaults::uses_only_template_conditions;
use crate::steps::template_inputs::{problems_in_run, StepInRun};
use crate::steps::{
    config_with_template_defaults, with_template_defaults, ResolvedStep, SatisfiedBy,
};
use crate::ui::surface::TerminalSurface;
use crate::ui::{
    already_passed_label, already_satisfied_label, check_passed_label, hints, OutputMode,
    StatusKind, UserInterface,
};

use super::dispatcher::{Command, CommandResult};

fn satisfied_label(satisfied_by: Option<SatisfiedBy>, description: &str) -> String {
    match satisfied_by {
        Some(SatisfiedBy::RecordedPass) => already_passed_label(description),
        Some(SatisfiedBy::SatisfiedWhen) => already_satisfied_label(description),
        Some(SatisfiedBy::Check) | None => check_passed_label(description),
    }
}

fn flag_value(path: Option<&Path>) -> Option<String> {
    path.map(|path| path.display().to_string())
}

/// The run command implementation.
#[derive(Clone)]
pub struct RunCommand {
    project_root: PathBuf,
    args: RunArgs,
    pub(super) remote_trust: RemoteTrust,
    config_override: Option<PathBuf>,
    project_flag: Option<PathBuf>,
    show_run_reasons: bool,
}

impl RunCommand {
    /// Create a new run command.
    pub fn new(project_root: &Path, args: RunArgs) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            args,
            remote_trust: RemoteTrust::default(),
            config_override: None,
            project_flag: None,
            show_run_reasons: false,
        }
    }

    /// Set the command arguments.
    pub fn with_args(mut self, args: RunArgs) -> Self {
        self.args = args;
        self
    }

    /// Set the value of `--project`, which suggested commands repeat.
    pub fn with_project_flag(mut self, project_flag: Option<PathBuf>) -> Self {
        self.project_flag = project_flag;
        self
    }

    /// Set whether to show why each step runs.
    pub fn with_run_reasons(mut self, show_run_reasons: bool) -> Self {
        self.show_run_reasons = show_run_reasons;
        self
    }

    /// Set how remote URLs that are not yet trusted are handled.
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
    pub fn args(&self) -> &RunArgs {
        &self.args
    }

    /// Build run options from args.
    pub(super) fn build_options(&self, config: &crate::config::BivvyConfig) -> RunOptions {
        let skip_behavior = match self.args.skip_behavior.as_str() {
            "skip_only" => SkipBehavior::SkipOnly,
            "run_anyway" => SkipBehavior::RunAnyway,
            _ => SkipBehavior::SkipWithDependents,
        };

        let diagnostic_funnel = if self.args.diagnostic_funnel {
            true
        } else if self.args.no_diagnostic_funnel {
            false
        } else {
            config.settings.execution.diagnostic_funnel
        };

        let step_mode = !self.args.step.is_empty();

        RunOptions {
            workflow: (!step_mode).then(|| self.args.workflow.clone()),
            steps: self.args.step.clone(),
            only: self.args.only.iter().cloned().collect(),
            skip: self.args.skip.iter().cloned().collect(),
            skip_behavior,
            force: self.args.force.iter().cloned().collect(),
            force_all: self.args.force_all,
            dry_run: self.args.dry_run,
            provided_requirements: HashSet::new(),
            active_environment: None,
            diagnostic_funnel,
            fresh: self.args.fresh,
            log_path: None,
            repeated_flags: RepeatedFlags {
                project: flag_value(self.project_flag.as_deref()),
                config: flag_value(self.config_override.as_deref()),
                environment: self.args.env.clone(),
            },
            show_run_reasons: self.show_run_reasons,
        }
    }

    /// Resolve the target environment using the priority chain.
    ///
    /// Returns the resolved environment and any detection warnings the
    /// caller should route to the UI.
    fn resolve_environment(
        &self,
        config: &crate::config::BivvyConfig,
    ) -> (ResolvedEnvironment, Vec<String>) {
        ResolvedEnvironment::resolve_from_config(self.args.env.as_deref(), &config.settings)
    }

    /// Resolve steps from configuration.
    ///
    /// Steps with a `template` field are resolved through the Registry,
    /// which merges template defaults with config overrides. Steps without
    /// a template are treated as inline definitions.
    #[cfg(test)]
    fn resolve_steps(
        &self,
        config: &crate::config::BivvyConfig,
        environment: Option<&str>,
        ui: &mut dyn UserInterface,
    ) -> Result<(HashMap<String, ResolvedStep>, Vec<String>)> {
        let registry = self.load_templates(config, ui)?;
        self.resolve_steps_with(&registry, config, environment)
    }

    fn load_templates(
        &self,
        config: &crate::config::BivvyConfig,
        ui: &mut dyn UserInterface,
    ) -> Result<Registry> {
        Registry::for_config(
            &self.project_root,
            &config.template_sources,
            &self.remote_trust_for_run(ui.is_interactive()),
            ui,
        )
    }

    fn resolve_steps_with(
        &self,
        registry: &Registry,
        config: &crate::config::BivvyConfig,
        environment: Option<&str>,
    ) -> Result<(HashMap<String, ResolvedStep>, Vec<String>)> {
        let warnings = registry.warnings().to_vec();

        let defaults = &config.settings.defaults;
        let global_rerun_window = defaults.rerun_window.as_deref().or(config
            .settings
            .execution
            .default_rerun_window
            .as_deref());

        let mut steps = HashMap::new();
        for (name, written_step) in &config.steps {
            let mut step_config = Cow::Borrowed(written_step);
            let mut resolved = if let Some(template_name) = &written_step.template {
                let (template, source) = registry.resolve(template_name)?;
                step_config = Cow::Owned(with_template_defaults(
                    written_step,
                    &template.step_with_inputs(&written_step.inputs),
                    environment,
                ));
                let mut step = ResolvedStep::from_template(
                    name,
                    template,
                    written_step,
                    &written_step.inputs,
                    environment,
                );
                step.execution.checks_look_in_known_folders = source == TemplateSource::Builtin
                    && installs_known_tool(&template.name)
                    && uses_only_template_conditions(written_step, environment);
                step
            } else {
                ResolvedStep::from_config(name, written_step, environment)
            };

            let env_override =
                environment.and_then(|env_name| step_config.scoping.environments.get(env_name));

            if step_config.behavior.auto_run.is_none() {
                resolved.behavior.auto_run = defaults.auto_run;
            }
            if step_config.behavior.prompt_on_rerun.is_none() {
                resolved.behavior.prompt_on_rerun = defaults.prompt_on_rerun;
            }
            if step_config.behavior.rerun_window.is_none()
                && env_override.and_then(|o| o.rerun_window.as_ref()).is_none()
            {
                if let Some(window_str) = global_rerun_window {
                    if let Ok(w) = window_str.parse() {
                        resolved.behavior.rerun_window = Some(w);
                    }
                }
            }
            if step_config.execution.timeout.is_none()
                && env_override.and_then(|o| o.timeout.as_ref()).is_none()
            {
                resolved.execution.timeout =
                    crate::steps::resolved::resolve_timeout(defaults.timeout.as_ref());
            }
            if step_config.execution.no_output_timeout.is_none()
                && env_override
                    .and_then(|o| o.no_output_timeout.as_ref())
                    .is_none()
            {
                resolved.execution.no_output_timeout =
                    crate::steps::resolved::resolve_timeout(defaults.no_output_timeout.as_ref());
            }
            if step_config.behavior.slot_weight.is_none()
                && env_override.and_then(|o| o.slot_weight).is_none()
            {
                resolved.behavior.slot_weight = defaults.slot_weight;
            }
            if step_config.behavior.reuse_recorded_result.is_none()
                && env_override.and_then(|o| o.reuse_recorded_result).is_none()
            {
                resolved.behavior.reuse_recorded_result = defaults.reuse_recorded_result;
            }

            steps.insert(name.clone(), resolved);
        }

        let filled = config_with_template_defaults(config, registry);
        let problems = self.step_setting_problems(&filled);
        if !problems.is_empty() {
            return Err(BivvyError::ConfigValidationError {
                message: problems.join("; "),
            });
        }
        Ok((steps, warnings))
    }

    fn step_setting_problems(&self, config: &crate::config::BivvyConfig) -> Vec<String> {
        crate::config::collect_state_validation_errors(config)
            .into_iter()
            .chain(crate::config::collect_requires_passed_validation_errors(
                config,
            ))
            .chain(crate::config::collect_change_check_errors(
                config,
                &self.project_root,
            ))
            .map(|issue| issue.message)
            .collect()
    }

    fn template_input_problems(
        registry: &Registry,
        config: &crate::config::BivvyConfig,
        needed_steps: &[NeededStep<'_>],
    ) -> Vec<String> {
        needed_steps
            .iter()
            .filter_map(|needed| {
                let written = config.steps.get(&needed.step.name)?;
                let template = registry.get(written.template.as_ref()?)?;
                let step = StepInRun {
                    written,
                    resolved: needed.step,
                    input_files: &needed.input_files,
                };
                Some(problems_in_run(&step, template, &config.vars))
            })
            .flatten()
            .collect()
    }

    fn resolve_scripts(
        &self,
        config: &crate::config::BivvyConfig,
        ui: &mut dyn UserInterface,
    ) -> Result<Option<MaterializedScripts>> {
        if config.scripts.is_empty() {
            return Ok(None);
        }

        let mut session = TrustSession::open(&self.remote_trust_for_run(ui.is_interactive()))?;
        let materialized = ScriptResolver::default()
            .resolve_with_trust(&config.scripts, &mut |url: &str| {
                session.verify(url, RemoteUrlKind::Script, ui)
            })
            .map_err(|e| {
                session
                    .take_error()
                    .unwrap_or_else(|| BivvyError::from_remote_failure(e))
            })?;
        session.finish()?;

        Ok(Some(materialized))
    }
}

fn remote_source_problems(config: &crate::config::BivvyConfig) -> Vec<String> {
    collect_remote_source_issues(config)
        .into_iter()
        .map(|issue| issue.message)
        .collect()
}

fn validate_only_steps_for_step_run(only: &[String], selected_steps: &[String]) -> Option<String> {
    if only.is_empty() {
        return None;
    }

    let selected_set: HashSet<&str> = selected_steps.iter().map(String::as_str).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut missing: Vec<&str> = Vec::new();
    for step in only {
        if seen.insert(step.as_str()) && !selected_set.contains(step.as_str()) {
            missing.push(step.as_str());
        }
    }

    if missing.is_empty() {
        return None;
    }

    let formatted_missing: Vec<String> = missing.iter().map(|s| format!("'{s}'")).collect();
    let (subject, verb) = if missing.len() == 1 {
        ("Step", "is")
    } else {
        ("Steps", "are")
    };

    Some(format!(
        "{subject} {} {verb} not in the selected --step list. Available steps: {}.",
        formatted_missing.join(", "),
        selected_steps.join(", ")
    ))
}

fn validate_only_steps(
    only: &[String],
    workflow_name: &str,
    env_default_workflow: &str,
    workflow_steps: &[String],
    config: &crate::config::BivvyConfig,
    project_root: &Path,
) -> Option<String> {
    if only.is_empty() {
        return None;
    }

    let workflow_step_set: HashSet<&str> = workflow_steps.iter().map(String::as_str).collect();
    let mut requested_unique: Vec<&str> = Vec::new();
    let mut seen_requested: HashSet<&str> = HashSet::new();
    let mut missing: Vec<&str> = Vec::new();
    for step in only {
        if seen_requested.insert(step.as_str()) {
            requested_unique.push(step.as_str());
            if !workflow_step_set.contains(step.as_str()) {
                missing.push(step.as_str());
            }
        }
    }

    if missing.is_empty() {
        return None;
    }

    let other_workflows = collect_other_workflow_step_sets(workflow_name, config, project_root);
    let formatted_missing: Vec<String> = missing.iter().map(|s| format!("'{s}'")).collect();
    let (subject, verb) = if missing.len() == 1 {
        ("Step", "is")
    } else {
        ("Steps", "are")
    };

    let mut message = format!(
        "{subject} {} {verb} not in workflow '{workflow_name}'.",
        formatted_missing.join(", ")
    );

    let full_match_workflows: Vec<&str> = other_workflows
        .iter()
        .filter(|(name, steps)| {
            (name != "default" || env_default_workflow == "default")
                && requested_unique.iter().all(|s| steps.contains(*s))
        })
        .map(|(name, _)| name.as_str())
        .collect();

    if let Some(suggested_wf) = full_match_workflows.first() {
        let wf_flag = if *suggested_wf == env_default_workflow {
            String::new()
        } else {
            format!(" -w {suggested_wf}")
        };
        message.push_str(&format!(
            " Try: bivvy run{wf_flag} --only={}",
            requested_unique.join(",")
        ));
    } else {
        let mut found_notes: Vec<String> = Vec::new();
        for step in &missing {
            let owners: Vec<&str> = other_workflows
                .iter()
                .filter(|(_, steps)| steps.contains(*step))
                .map(|(name, _)| name.as_str())
                .collect();
            if !owners.is_empty() {
                found_notes.push(format!("'{step}' ({})", owners.join(", ")));
            }
        }
        if !found_notes.is_empty() {
            message.push_str(&format!(
                " Found in other workflows: {}.",
                found_notes.join(", ")
            ));
        }
    }

    if !workflow_steps.is_empty() {
        message.push_str(&format!(
            " Available steps in '{workflow_name}': {}.",
            workflow_steps.join(", ")
        ));
    }

    Some(message)
}

fn collect_other_workflow_step_sets(
    current_workflow: &str,
    config: &crate::config::BivvyConfig,
    project_root: &Path,
) -> Vec<(String, HashSet<String>)> {
    let names = discover_all_workflow_names(project_root, config);
    let discovery = Discovery::new(project_root);

    let mut result = Vec::new();
    for name in names {
        if name == current_workflow {
            continue;
        }
        let step_set: HashSet<String> = if config.workflows.contains_key(&name) {
            match crate::config::resolve_workflow(config, &name) {
                Ok(resolved) => resolved.step_names().into_iter().collect(),
                Err(err) => {
                    tracing::warn!(
                        "Failed to resolve workflow '{}' while validating --only: {}",
                        name,
                        err
                    );
                    config.workflows[&name]
                        .steps
                        .iter()
                        .filter_map(|entry| entry.as_step().map(String::from))
                        .collect()
                }
            }
        } else {
            match discovery.workflow_header(&name) {
                Ok(header) => header.step_names.into_iter().collect(),
                Err(err) => {
                    tracing::warn!(
                        "Failed to read workflow header '{}' while validating --only: {}",
                        name,
                        err
                    );
                    HashSet::new()
                }
            }
        };
        if !step_set.is_empty() {
            result.push((name, step_set));
        }
    }
    result
}

impl RunCommand {
    fn emit_error(&self, ui: &mut dyn UserInterface, code: i32, kind: &str, message: &str) {
        if self.args.json {
            let report = JsonErrorReport::new(code, kind, message, None);
            match serde_json::to_string_pretty(&report) {
                Ok(rendered) => eprintln!("{}", rendered),
                Err(_) => eprintln!("Error: {}", message),
            }
        } else {
            ui.error(message);
        }
    }

    fn refuse_invalid_configuration(
        &self,
        ui: &mut dyn UserInterface,
        problems: Vec<String>,
    ) -> Option<CommandResult> {
        if problems.is_empty() {
            return None;
        }
        self.emit_error(
            ui,
            EXIT_CONFIG_ERROR,
            "config",
            &format!("Invalid configuration: {}", problems.join("; ")),
        );
        Some(CommandResult::failure(EXIT_CONFIG_ERROR))
    }

    fn emit_warning(&self, ui: &mut dyn UserInterface, message: &str) {
        if !self.args.json {
            ui.warning(message);
        }
    }

    fn report_unsaved_result(&self, ui: &mut dyn UserInterface, problem: &str) {
        if self.args.json {
            eprintln!("{problem}");
        } else {
            ui.warning(problem);
        }
    }

    fn remote_trust_for_run(&self, is_interactive: bool) -> RemoteTrust {
        self.remote_trust.without_prompt_when(
            self.args.non_interactive || self.args.json || self.args.ci || !is_interactive,
        )
    }

    fn with_load_ui<T>(
        &self,
        ui: &mut dyn UserInterface,
        load: impl FnOnce(&mut dyn UserInterface) -> T,
    ) -> T {
        if self.args.json {
            load(&mut SilentRunUI::new())
        } else {
            load(ui)
        }
    }
}

impl Command for RunCommand {
    fn execute(&self, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        let started_at = chrono::Utc::now();
        let run_id = SessionId::new().as_str();
        let remote_trust = self.remote_trust_for_run(ui.is_interactive());

        let step_mode = !self.args.step.is_empty();

        let (config, extends_warnings) = if let Some(ref override_path) = self.config_override {
            let loaded = match crate::config::load_config_file(override_path) {
                Ok(c) => c,
                Err(e) => {
                    self.emit_error(
                        ui,
                        EXIT_CONFIG_ERROR,
                        "config",
                        &format!(
                            "Failed to load config from {}: {}",
                            override_path.display(),
                            e
                        ),
                    );
                    return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
                }
            };
            if let Some(refused) =
                self.refuse_invalid_configuration(ui, remote_source_problems(&loaded))
            {
                return Ok(refused);
            }
            if loaded.extends.is_some() {
                self.with_load_ui(ui, |load_ui| {
                    resolve_extends_with_trust_and_warnings(
                        loaded,
                        &ExtendsResolver::default(),
                        remote_trust.policy(),
                        remote_trust.store_path(),
                        load_ui,
                    )
                })?
            } else {
                (loaded, Vec::new())
            }
        } else if step_mode {
            let unresolved = match load_for_steps_unresolved(&self.project_root) {
                Ok(config) => config,
                Err(BivvyError::ConfigNotFound { .. }) => {
                    self.emit_error(
                        ui,
                        EXIT_CONFIG_ERROR,
                        "config",
                        "No configuration found. Run 'bivvy init' first.",
                    );
                    return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
                }
                Err(e) => return Err(e),
            };
            if let Some(refused) =
                self.refuse_invalid_configuration(ui, remote_source_problems(&unresolved))
            {
                return Ok(refused);
            }
            self.with_load_ui(ui, |load_ui| {
                resolve_extends_with_trust_and_warnings(
                    unresolved,
                    &ExtendsResolver::default(),
                    remote_trust.policy(),
                    remote_trust.store_path(),
                    load_ui,
                )
            })?
        } else {
            let phase1 = match load_project_config(&self.project_root) {
                Ok(c) => c,
                Err(BivvyError::ConfigNotFound { .. }) => {
                    self.emit_error(
                        ui,
                        EXIT_CONFIG_ERROR,
                        "config",
                        "No configuration found. Run 'bivvy init' first.",
                    );
                    return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
                }
                Err(e) => return Err(e),
            };

            let (phase1_env, phase1_warnings) = ResolvedEnvironment::resolve_from_config(
                self.args.env.as_deref(),
                &phase1.settings,
            );
            for w in &phase1_warnings {
                self.emit_warning(ui, w);
            }
            let resolved_name = if self.args.workflow == "default" {
                phase1
                    .settings
                    .environment_profiles
                    .environments
                    .get(&phase1_env.name)
                    .and_then(|env_config| env_config.default_workflow.clone())
                    .unwrap_or_else(|| self.args.workflow.clone())
            } else {
                self.args.workflow.clone()
            };

            let has_extends = phase1
                .extends
                .as_ref()
                .is_some_and(|extends| !extends.is_empty());
            let discovery = Discovery::new(&self.project_root);
            let workflow_known = has_extends
                || phase1.workflows.contains_key(&resolved_name)
                || discovery
                    .workflow_names()
                    .iter()
                    .any(|n| n == &resolved_name);
            if !workflow_known {
                let mut available: Vec<String> = phase1.workflows.keys().cloned().collect();
                available.extend(discovery.workflow_names());
                available.sort();
                available.dedup();
                let hint = if available.is_empty() {
                    String::new()
                } else {
                    format!(" Available: {}", available.join(", "))
                };
                self.emit_error(
                    ui,
                    EXIT_CONFIG_ERROR,
                    "config",
                    &format!("Unknown workflow: {}.{}", resolved_name, hint),
                );
                return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
            }

            let unresolved = match load_for_run_unresolved(&self.project_root, &resolved_name) {
                Ok(config) => config,
                Err(BivvyError::ConfigNotFound { .. }) => {
                    self.emit_error(
                        ui,
                        EXIT_CONFIG_ERROR,
                        "config",
                        "No configuration found. Run 'bivvy init' first.",
                    );
                    return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
                }
                Err(e) => return Err(e),
            };
            if let Some(refused) =
                self.refuse_invalid_configuration(ui, remote_source_problems(&unresolved))
            {
                return Ok(refused);
            }
            self.with_load_ui(ui, |load_ui| {
                resolve_extends_with_trust_and_warnings(
                    unresolved,
                    &ExtendsResolver::default(),
                    remote_trust.policy(),
                    remote_trust.store_path(),
                    load_ui,
                )
            })?
        };

        for warning in &extends_warnings {
            self.emit_warning(ui, warning);
        }

        if let Some(refused) =
            self.refuse_invalid_configuration(ui, remote_source_problems(&config))
        {
            return Ok(refused);
        }

        let materialized_scripts =
            self.with_load_ui(ui, |load_ui| self.resolve_scripts(&config, load_ui))?;
        if let Some(ref scripts) = materialized_scripts {
            for warning in &scripts.warnings {
                self.emit_warning(ui, warning);
            }
        }

        if self.args.ci {
            self.emit_warning(
                ui,
                "--ci is deprecated and will be removed in 2.0. \
                 Use --non-interactive and --env ci instead.",
            );
        }

        let mut deprecation_warnings =
            crate::lint::rules::deprecated_fields::collect_deprecation_warnings(&config);

        {
            let config_file_paths: Vec<std::path::PathBuf> =
                if let Some(ref p) = self.config_override {
                    vec![p.clone()]
                } else {
                    let paths = ConfigPaths::discover(&self.project_root);
                    paths
                        .all_existing()
                        .iter()
                        .map(|p| p.to_path_buf())
                        .collect()
                };
            let refs: Vec<&std::path::Path> =
                config_file_paths.iter().map(|p| p.as_path()).collect();
            deprecation_warnings.extend(
                crate::lint::rules::deprecated_fields::collect_raw_yaml_deprecation_warnings(&refs),
            );
        }

        let unknown_field_warnings = config.unknown_field_warnings();

        for warning in deprecation_warnings.iter().chain(&unknown_field_warnings) {
            self.emit_warning(ui, warning);
        }

        if let Some(refused) =
            self.refuse_invalid_configuration(ui, config.settings.run_slots.validation_errors())
        {
            return Ok(refused);
        }

        let state_errors = self.step_setting_problems(&config);
        if let Some(refused) = self.refuse_invalid_configuration(ui, state_errors) {
            return Ok(refused);
        }

        if !self.args.json && ui.output_mode() == OutputMode::Normal {
            ui.set_output_mode(config.settings.defaults.output.into());
        }

        let (resolved_env, env_warnings) = self.resolve_environment(&config);
        for w in &env_warnings {
            self.emit_warning(ui, w);
        }
        let env_name = resolved_env.name.clone();

        if !resolved_env.is_known(&config) {
            self.emit_warning(
                ui,
                &format!(
                    "Unknown environment '{}'. It is not defined in settings.environments \
                     or a built-in. Step overrides for this environment will have no effect.",
                    env_name
                ),
            );
        }

        let provided_requirements: HashSet<String> = config
            .settings
            .environment_profiles
            .environments
            .get(&env_name)
            .map(|env_config| env_config.provided_requirements.iter().cloned().collect())
            .unwrap_or_default();

        let default_workflow_name = config
            .settings
            .environment_profiles
            .environments
            .get(&env_name)
            .and_then(|env_config| env_config.default_workflow.clone())
            .unwrap_or_else(|| "default".to_string());

        let (workflow_name, resolved_workflow) = if step_mode {
            let resolved = match resolve_step_list(&config, &self.args.step) {
                Ok(r) => r,
                Err(BivvyError::ConfigValidationError { message }) => {
                    self.emit_error(ui, EXIT_CONFIG_ERROR, "config", &message);
                    return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
                }
                Err(e) => return Err(e),
            };
            if let Some(err_msg) =
                validate_only_steps_for_step_run(&self.args.only, &resolved.step_names())
            {
                self.emit_error(ui, EXIT_CONFIG_ERROR, "config", &err_msg);
                return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
            }
            (None, resolved)
        } else {
            let name = if self.args.workflow == "default" {
                default_workflow_name.clone()
            } else {
                self.args.workflow.clone()
            };

            let resolved = match crate::config::resolve_workflow(&config, &name) {
                Ok(r) => r,
                Err(BivvyError::ConfigValidationError { message }) => {
                    self.emit_error(ui, EXIT_CONFIG_ERROR, "config", &message);
                    return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
                }
                Err(e) => return Err(e),
            };

            if let Some(err_msg) = validate_only_steps(
                &self.args.only,
                &name,
                &default_workflow_name,
                &resolved.step_names(),
                &config,
                &self.project_root,
            ) {
                self.emit_error(ui, EXIT_CONFIG_ERROR, "config", &err_msg);
                return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
            }
            (Some(name), resolved)
        };

        let app_name = config.app_name.as_deref().unwrap_or("project").to_string();
        let step_count = resolved_workflow.steps.len();
        let run_header = RunHeader {
            app_name,
            version: crate::updates::version::VERSION.to_string(),
            workflow: workflow_name.clone(),
            step_count,
            env_name: env_name.clone(),
        };

        let force_non_interactive = self.args.non_interactive || self.args.json || self.args.ci;
        let surface: Option<std::sync::Arc<TerminalSurface>> =
            if !self.args.json && !force_non_interactive && ui.is_interactive() {
                TerminalSurface::try_new()
            } else {
                None
            };
        let mut workflow_display: Box<dyn WorkflowDisplay> = if self.args.json {
            Box::new(SilentWorkflowDisplay::new())
        } else {
            match surface.as_ref() {
                Some(s) => Box::new(TerminalWorkflowDisplay::new(
                    std::sync::Arc::clone(s),
                    ui.output_mode(),
                )),
                None => Box::new(NonInteractiveWorkflowDisplay::new(ui.output_mode())),
            }
        };

        if let Some(s) = &surface {
            ui.attach_surface(std::sync::Arc::clone(s));
        }

        if !self.args.suppress_header && !self.args.json {
            workflow_display.show_run_header(&run_header);
        }

        if self.args.dry_run && !self.args.json {
            let theme = if crate::ui::should_use_colors() {
                crate::ui::BivvyTheme::new()
            } else {
                crate::ui::BivvyTheme::plain()
            };
            ui.message("");
            ui.message(
                &theme
                    .error
                    .apply_to("Running in dry-run mode - no commands will be executed")
                    .to_string(),
            );
            ui.message("");
        }

        let project_id = ProjectId::for_config(&self.project_root, &config)?;

        let (mut state, baseline_migrations) = StateStore::load(&project_id)?;

        let templates = self.with_load_ui(ui, |load_ui| self.load_templates(&config, load_ui))?;
        let resolved_steps = self.resolve_steps_with(&templates, &config, Some(&env_name));
        let (steps, template_warnings) = match resolved_steps {
            Err(BivvyError::ConfigValidationError { message }) => {
                self.emit_error(
                    ui,
                    EXIT_CONFIG_ERROR,
                    "config",
                    &format!("Invalid configuration: {message}"),
                );
                return Ok(CommandResult::failure(EXIT_CONFIG_ERROR));
            }
            resolved => resolved?,
        };
        for warning in &template_warnings {
            self.emit_warning(ui, warning);
        }

        let workflow_non_interactive = force_non_interactive;
        let step_overrides = resolved_workflow.step_overrides_map();

        let mut options = self.build_options(&config);
        options.force.extend(resolved_workflow.forced_steps());
        options.workflow = workflow_name.clone();
        options.steps = self.args.step.clone();
        options.provided_requirements = provided_requirements;
        options.active_environment = Some(env_name.clone());

        let mut snapshot_store = crate::snapshots::SnapshotStore::load_for_project(&project_id);

        for migration in &baseline_migrations {
            use crate::snapshots::SnapshotKey;
            let key = SnapshotKey::project(&migration.step_name, "v1_migrated");
            snapshot_store.record_baseline(
                &key,
                "_last_run",
                migration.hash.clone(),
                format!(
                    "migrated from v1 watches_hash for step '{}'",
                    migration.step_name
                ),
            );
        }

        let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store)
            .with_step_results(StepResultStore::load(project_id.step_results_path()));
        if !self.args.dry_run {
            runner = runner.with_state_project_id(project_id.clone());
        }

        let needed_steps = runner.steps_needed_by(&options)?;
        let input_problems = Self::template_input_problems(&templates, &config, &needed_steps);
        if let Some(refused) = self.refuse_invalid_configuration(ui, input_problems) {
            return Ok(refused);
        }

        let probe = EnvironmentProbe::run();
        let req_registry = RequirementRegistry::new().with_custom(&config.requirements);
        let mut gap_checker = GapChecker::new(&req_registry, &probe, &self.project_root);

        let resolved_vars = evaluate_vars(&config.vars, &self.project_root)?;

        let mut ctx = InterpolationContext::new().with_vars(resolved_vars);

        let base_env = match workflow_name.as_deref() {
            Some(wf) => crate::config::build_yaml_env_stack(&config, wf, &self.project_root)?,
            None => {
                crate::config::build_yaml_env_stack_for_chain(&config, &[], &self.project_root)?
            }
        }
        .resolve();
        let mut process_env: HashMap<String, String> = std::env::vars().collect();

        if let Some(ref scripts) = materialized_scripts {
            scripts.apply_to_interpolation(&mut ctx);
            scripts.apply_to_env(&mut process_env);
        }
        gap_checker = gap_checker.with_search_path(process_env.get("PATH").map(String::as_str));
        let mut own_vars: HashMap<String, String> = std::env::vars().collect();
        if let Some(path) = process_env.get("PATH") {
            own_vars.insert("PATH".to_string(), path.clone());
        }
        let mut project_vars = base_env.clone();
        project_vars.extend(process_env.clone());
        runner = runner.with_installer(context_for(InstallEnvironment {
            project_root: self.project_root.clone(),
            vars: own_vars,
            project_vars,
            secret_env: config.settings.env_vars.secret_env.clone(),
            templates,
            platform: Platform::current(),
        }));

        let mut event_bus = crate::logging::EventBus::new();
        if config.settings.logging.logging {
            if let Ok(mut logger) = crate::logging::EventLogger::new(
                crate::logging::default_log_dir(),
                &run_id,
                config.settings.logging.to_retention_policy(),
            ) {
                options.log_path = Some(logger.log_path().to_path_buf());
                let sensitive: Vec<String> = config
                    .steps
                    .iter()
                    .filter(|(_, s)| s.behavior.sensitive)
                    .map(|(name, _)| name.clone())
                    .collect();
                logger.set_sensitive_steps(sensitive);
                event_bus.add_consumer(Box::new(logger));
            }
        }

        let tree_id = capture_starting_tree(&self.project_root);
        let config_hash = compute_config_hash(&config)?;

        let session_args = match workflow_name.as_deref() {
            Some(wf) => vec![wf.to_string()],
            None => vec!["--step".to_string(), self.args.step.join(",")],
        };
        event_bus.emit(&crate::logging::BivvyEvent::SessionStarted {
            command: "run".to_string(),
            args: session_args,
            version: crate::updates::version::VERSION.to_string(),
            os: Some(std::env::consts::OS.to_string()),
            working_directory: Some(self.project_root.display().to_string()),
        });

        {
            let config_path = if let Some(ref override_path) = self.config_override {
                override_path.display().to_string()
            } else {
                let paths = ConfigPaths::discover(&self.project_root);
                paths
                    .project
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| ".bivvy/config.yml".to_string())
            };
            event_bus.emit(&crate::logging::BivvyEvent::ConfigLoaded {
                config_path,
                parse_duration_ms: None,
                deprecation_warnings: deprecation_warnings.clone(),
            });
        }

        let mut satisfaction_cache = if options.fresh {
            crate::state::SatisfactionCache::empty(project_id.satisfaction_path())
        } else {
            crate::state::SatisfactionCache::load(project_id.satisfaction_path())
        };

        let mut silent_run_ui = SilentRunUI::new();
        let runner_ui: &mut dyn UserInterface = if self.args.json {
            &mut silent_run_ui
        } else {
            ui
        };

        let run_ctx = RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: &self.project_root,
            base_env: &base_env,
            process_env: &process_env,
        };
        let run_inputs = RunInputs {
            gap_checker: Some(&mut gap_checker),
            state: Some(&mut state),
            satisfaction_cache: &mut satisfaction_cache,
        };
        let run_channels = RunChannels {
            ui: runner_ui,
            workflow_display: workflow_display.as_mut(),
            event_bus: &mut event_bus,
        };
        let result = runner.run_with_ui(
            &run_ctx,
            run_inputs,
            run_channels,
            workflow_non_interactive,
            &step_overrides,
        );
        let unsaved_results = runner.step_results().map(SharedResults::take_problems);
        for problem in unsaved_results.into_iter().flatten() {
            self.report_unsaved_result(ui, &problem);
        }
        let result = result?;

        if !self.args.dry_run {
            state.save(&project_id)?;

            if let Err(e) = runner.snapshot_store_mut().save() {
                tracing::warn!("Failed to save snapshot store: {}", e);
            }

            if let Some(step_results) = runner.step_results() {
                let max_entries = config.settings.state.effective_max_entries();
                if let Err(e) = step_results.save(max_entries) {
                    tracing::warn!("Failed to save which step results were used: {}", e);
                }
            }
        }

        let finished_at = chrono::Utc::now();
        let exit_code = exit_code_for_workflow(&result);
        let cmd_result = if exit_code == EXIT_SUCCESS {
            CommandResult::success()
        } else {
            CommandResult::failure(exit_code)
        };

        if !self.args.json {
            let steps_satisfied = result.steps.iter().filter(|s| s.was_check_passed()).count();
            let steps_run = result.steps.len();
            let steps_skipped = result.skipped.len();
            let failed_steps: Vec<String> = result
                .steps
                .iter()
                .filter(|s| !s.success && !s.skipped && !s.cancelled)
                .map(|s| s.name.clone())
                .collect();

            let step_results: Vec<StepSummary> = result
                .steps
                .iter()
                .map(|s| StepSummary {
                    name: s.name.clone(),
                    status: StatusKind::from(s.status()),
                    duration: if s.duration.as_millis() > 0 {
                        Some(s.duration)
                    } else {
                        None
                    },
                    detail: if let Some(ref rd) = s.recovery_detail {
                        Some(rd.clone())
                    } else if s.skipped {
                        Some(
                            s.check_result
                                .as_ref()
                                .map(|c| c.description.clone())
                                .unwrap_or_else(|| "already complete".to_string()),
                        )
                    } else if s.success && s.check_result.is_some() && s.duration.as_millis() == 0 {
                        s.check_result
                            .as_ref()
                            .map(|check| satisfied_label(s.satisfied_by, &check.description))
                    } else if !s.success && !s.skipped {
                        s.error.clone()
                    } else {
                        None
                    },
                })
                .collect();

            let summary = RunSummary {
                step_results,
                total_duration: result.duration,
                steps_run,
                steps_skipped,
                steps_satisfied,
                success: result.success,
                failed_steps: failed_steps.clone(),
            };

            workflow_display.show_run_summary(&summary);

            if exit_code == EXIT_SUCCESS {
                workflow_display.hint(hints::after_successful_run());
            } else if result.cancelled {
                workflow_display.hint("Workflow cancelled.");
            } else if result.aborted {
                workflow_display.hint("Workflow aborted by user. Re-run to resume.");
            } else if exit_code == EXIT_STEP_BLOCKED {
                workflow_display.hint(
                    "One or more steps were blocked. Resolve the blocking condition and re-run.",
                );
            } else if let Some(ref wf) = workflow_name {
                let hint_workflow = (wf != &default_workflow_name).then_some(wf.as_str());
                workflow_display.hint(&hints::after_failed_run_for_workflow(
                    hint_workflow,
                    &failed_steps,
                ));
            } else {
                let retry_steps = if failed_steps.is_empty() {
                    &self.args.step
                } else {
                    &failed_steps
                };
                workflow_display.hint(&hints::after_failed_run_for_steps(retry_steps));
            }
        }

        ui.detach_surface();

        event_bus.emit(&crate::logging::BivvyEvent::SessionEnded {
            exit_code,
            duration_ms: result.duration.as_millis() as u64,
        });
        drop(event_bus);

        for lock_id in &result.cancel_lock_ids {
            crate::runner::acknowledge_cancellation(&self.project_root, lock_id);
        }

        if self.args.json {
            let run_status = if result.cancelled {
                RunJsonStatus::Interrupted
            } else if exit_code == EXIT_SUCCESS {
                RunJsonStatus::Completed
            } else if exit_code == EXIT_STEP_BLOCKED {
                RunJsonStatus::Blocked
            } else {
                RunJsonStatus::Failed
            };
            let report = RunJsonReport::build(
                RunReportMetadata {
                    run_id: &run_id,
                    status: run_status,
                    exit_code,
                    workflow: workflow_name.as_deref(),
                    environment: &env_name,
                    started_at,
                    finished_at,
                    duration_ms: result.duration.as_millis() as u64,
                    config_hash: &config_hash,
                    tree_id: tree_id.as_deref(),
                    log_path: options.log_path.as_deref(),
                    resume_token: None,
                },
                result.step_reports,
            );
            let rendered = serde_json::to_string_pretty(&report)
                .map_err(|e| anyhow::anyhow!("JSON serialization failed: {e}"))?;
            ui.message(&rendered);
        }

        Ok(cmd_result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TrustPolicy;
    use crate::ui::{MockUI, UiState};
    use std::fs;
    use tempfile::TempDir;

    fn setup_project(config_content: &str) -> TempDir {
        let temp = TempDir::new().unwrap();
        let bivvy_dir = temp.path().join(".bivvy");
        fs::create_dir_all(&bivvy_dir).unwrap();
        fs::write(bivvy_dir.join("config.yml"), config_content).unwrap();
        temp
    }

    #[test]
    fn remote_trust_for_run_rejects_prompt_when_no_one_can_answer() {
        let temp = TempDir::new().unwrap();
        let trust_with = |policy| RemoteTrust::new(policy, temp.path().join("trusted_urls.yml"));

        for args in [
            RunArgs {
                non_interactive: true,
                ..Default::default()
            },
            RunArgs {
                json: true,
                ..Default::default()
            },
            RunArgs {
                ci: true,
                ..Default::default()
            },
        ] {
            for (policy, expected) in [
                (TrustPolicy::Prompt, TrustPolicy::Reject),
                (TrustPolicy::TrustAll, TrustPolicy::TrustAll),
                (TrustPolicy::Reject, TrustPolicy::Reject),
            ] {
                let cmd = RunCommand::new(temp.path(), args.clone())
                    .with_remote_trust(trust_with(policy));
                assert_eq!(cmd.remote_trust_for_run(true).policy(), expected);
            }
        }

        for (policy, expected) in [
            (TrustPolicy::Prompt, TrustPolicy::Reject),
            (TrustPolicy::TrustAll, TrustPolicy::TrustAll),
            (TrustPolicy::Reject, TrustPolicy::Reject),
        ] {
            let cmd = RunCommand::new(temp.path(), RunArgs::default())
                .with_remote_trust(trust_with(policy));
            assert_eq!(cmd.remote_trust_for_run(false).policy(), expected);
        }

        for policy in [
            TrustPolicy::Prompt,
            TrustPolicy::TrustAll,
            TrustPolicy::Reject,
        ] {
            let cmd = RunCommand::new(temp.path(), RunArgs::default())
                .with_remote_trust(trust_with(policy));
            let trust = cmd.remote_trust_for_run(true);
            assert_eq!(trust.policy(), policy);
            assert_eq!(trust.store_path(), temp.path().join("trusted_urls.yml"));
        }
    }

    #[test]
    fn refuse_invalid_configuration_fails_with_exit_2_and_joined_message() {
        let temp = TempDir::new().unwrap();
        let cmd = RunCommand::new(temp.path(), RunArgs::default());
        let mut ui = MockUI::new();

        assert!(cmd
            .refuse_invalid_configuration(&mut ui, Vec::new())
            .is_none());
        let refused = cmd
            .refuse_invalid_configuration(&mut ui, vec!["first".to_string(), "second".to_string()])
            .unwrap();

        assert!(!refused.success);
        assert_eq!(refused.exit_code, EXIT_CONFIG_ERROR);
        assert_eq!(
            ui.errors(),
            &["Invalid configuration: first; second".to_string()]
        );
    }

    #[test]
    fn remote_source_problems_lists_messages() {
        let config: crate::config::BivvyConfig =
            serde_yaml::from_str("scripts:\n  gate.sh:\n    url: ftp://example.com/gate.sh\n")
                .unwrap();

        assert_eq!(
            remote_source_problems(&config),
            vec!["Script 'gate.sh' URL must be HTTP/HTTPS: ftp://example.com/gate.sh".to_string()]
        );
    }

    #[test]
    fn run_command_creation() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        assert_eq!(cmd.project_root(), temp.path());
    }

    #[test]
    fn run_command_args() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs {
            workflow: "custom".to_string(),
            dry_run: true,
            ..Default::default()
        };

        let cmd = RunCommand::new(temp.path(), args);

        assert_eq!(cmd.args().workflow, "custom");
        assert!(cmd.args().dry_run);
    }

    #[test]
    fn build_options_default() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        let options = cmd.build_options(&crate::config::BivvyConfig::default());

        assert!(options.only.is_empty());
        assert!(options.skip.is_empty());
        assert!(!options.dry_run);
    }

    #[test]
    fn build_options_with_skip() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs {
            skip: vec!["step1".to_string(), "step2".to_string()],
            ..Default::default()
        };

        let cmd = RunCommand::new(temp.path(), args);
        let options = cmd.build_options(&crate::config::BivvyConfig::default());

        assert!(options.skip.contains("step1"));
        assert!(options.skip.contains("step2"));
    }

    #[test]
    fn build_options_skip_behavior() {
        let temp = TempDir::new().unwrap();

        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        assert_eq!(
            cmd.build_options(&crate::config::BivvyConfig::default())
                .skip_behavior,
            SkipBehavior::SkipWithDependents
        );

        let args = RunArgs {
            skip_behavior: "skip_only".to_string(),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        assert_eq!(
            cmd.build_options(&crate::config::BivvyConfig::default())
                .skip_behavior,
            SkipBehavior::SkipOnly
        );

        let args = RunArgs {
            skip_behavior: "run_anyway".to_string(),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        assert_eq!(
            cmd.build_options(&crate::config::BivvyConfig::default())
                .skip_behavior,
            SkipBehavior::RunAnyway
        );
    }

    #[test]
    fn execute_with_no_config_returns_error() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(!result.success);
        assert_eq!(result.exit_code, 2);
    }

    #[test]
    fn execute_with_unknown_workflow() {
        let config = r#"
app_name: test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs {
            workflow: "nonexistent".to_string(),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(!result.success);
        assert_eq!(result.exit_code, 2);
    }

    #[test]
    fn execute_dry_run_success() {
        let config = r#"
app_name: Test Project
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs {
            dry_run: true,
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn execute_real_workflow() {
        let config = r#"
app_name: Test Project
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn portable_workflow_file_runs_end_to_end() {
        let temp = TempDir::new().unwrap();
        let bivvy_dir = temp.path().join(".bivvy");
        let workflows_dir = bivvy_dir.join("workflows");
        fs::create_dir_all(&workflows_dir).unwrap();
        fs::write(bivvy_dir.join("config.yml"), "app_name: Portable").unwrap();
        fs::write(
            workflows_dir.join("greet.yml"),
            r#"
description: "Greet the user"
steps:
  hello:
    command: echo hello
workflow:
  steps:
    - hello
"#,
        )
        .unwrap();

        let args = RunArgs {
            workflow: "greet".to_string(),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();
        assert!(result.success, "portable workflow should run successfully");
    }

    #[test]
    fn malformed_sibling_workflow_does_not_break_named_run() {
        let temp = TempDir::new().unwrap();
        let bivvy_dir = temp.path().join(".bivvy");
        let workflows_dir = bivvy_dir.join("workflows");
        fs::create_dir_all(&workflows_dir).unwrap();
        fs::write(bivvy_dir.join("config.yml"), "app_name: Test").unwrap();
        fs::write(
            workflows_dir.join("good.yml"),
            r#"
steps:
  hello:
    command: echo hello
workflow:
  steps:
    - hello
"#,
        )
        .unwrap();
        fs::write(
            workflows_dir.join("broken.yml"),
            "this: is: not: valid: yaml: at all",
        )
        .unwrap();

        let args = RunArgs {
            workflow: "good".to_string(),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();
        assert!(
            result.success,
            "named workflow should run despite broken sibling"
        );
    }

    #[test]
    fn execute_success_does_not_duplicate_message() {
        let config = r#"
app_name: Test Project
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();
    }

    #[test]
    fn execute_singular_step_grammar() {
        let config = r#"
app_name: Test Project
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();
    }

    #[test]
    fn execute_plural_steps_grammar() {
        let config = r#"
app_name: Test Project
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
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();
    }

    #[test]
    fn execute_dry_run_message_is_styled_in_red_with_blank_lines() {
        let config = r#"
app_name: Test Project
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs {
            dry_run: true,
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        let messages = ui.messages();
        let idx = messages
            .iter()
            .position(|m| m.contains("Running in dry-run mode"))
            .expect("dry-run message should be emitted");

        assert!(idx > 0, "dry-run message must be preceded by a blank line");
        assert!(
            messages[idx - 1].is_empty(),
            "expected blank line before dry-run message, got {:?}",
            messages[idx - 1]
        );
        assert!(
            messages.get(idx + 1).is_some_and(|m| m.is_empty()),
            "expected blank line after dry-run message, got {:?}",
            messages.get(idx + 1)
        );

        let dry_run_msg = &messages[idx];
        assert!(!messages.iter().any(|m| m.contains("Config:")));
        if crate::ui::should_use_colors() {
            assert!(
                dry_run_msg.contains("\x1b[31m") || dry_run_msg.contains("\x1b[1;31m"),
                "expected red ANSI escape in dry-run message, got {:?}",
                dry_run_msg
            );
        }
    }

    #[test]
    fn execute_skipped_step_summary_shows_check_description() {
        let config = r#"
app_name: Test Project
steps:
  hello:
    command: echo hello
    check:
      type: execution
      command: "exit 0"
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();
    }

    #[test]
    fn resolve_steps_uses_template_for_brew_bundle() {
        let config_yaml = r#"
app_name: test
steps:
  brew:
    template: brew-bundle
workflows:
  default:
    steps: [brew]
"#;
        let temp = setup_project(config_yaml);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        let config = load_merged_config(temp.path()).unwrap();
        let (steps, _) = cmd
            .resolve_steps(&config, None, &mut MockUI::new())
            .unwrap();

        let brew_step = steps.get("brew").unwrap();
        assert!(
            !brew_step.execution.command.is_empty(),
            "template step should have a command from the brew-bundle template"
        );
        assert!(
            brew_step.execution.command.contains("brew"),
            "brew-bundle template command should mention brew, got: {}",
            brew_step.execution.command
        );
    }

    #[test]
    fn resolve_steps_errors_on_unknown_template() {
        let config_yaml = r#"
app_name: test
steps:
  bad:
    template: nonexistent_template_xyz
workflows:
  default:
    steps: [bad]
"#;
        let temp = setup_project(config_yaml);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        let config = load_merged_config(temp.path()).unwrap();
        let result = cmd.resolve_steps(&config, None, &mut MockUI::new());

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            matches!(err, BivvyError::UnknownTemplate { .. }),
            "expected UnknownTemplate, got: {}",
            err
        );
    }

    #[test]
    fn resolve_steps_inline_step_still_works() {
        let config_yaml = r#"
app_name: test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config_yaml);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        let config = load_merged_config(temp.path()).unwrap();
        let (steps, _) = cmd
            .resolve_steps(&config, None, &mut MockUI::new())
            .unwrap();

        let hello_step = steps.get("hello").unwrap();
        assert_eq!(hello_step.execution.command, "echo hello");
    }

    #[test]
    fn execute_dry_run_with_template_shows_real_command() {
        let config_yaml = r#"
app_name: test
steps:
  brew:
    template: brew-bundle
workflows:
  default:
    steps: [brew]
"#;
        let temp = setup_project(config_yaml);
        let args = RunArgs {
            dry_run: true,
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn execute_applies_config_default_output() {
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
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert_eq!(ui.output_mode(), crate::ui::OutputMode::Quiet);
    }

    #[test]
    fn execute_cli_verbose_overrides_config_default() {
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
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::with_mode(crate::ui::OutputMode::Verbose);

        cmd.execute(&mut ui).unwrap();

        assert_eq!(ui.output_mode(), crate::ui::OutputMode::Verbose);
    }

    #[test]
    fn build_options_has_empty_provided_requirements() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        let options = cmd.build_options(&crate::config::BivvyConfig::default());

        assert!(options.provided_requirements.is_empty());
    }

    #[test]
    fn resolve_environment_fallback_when_no_config() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        let config = crate::config::BivvyConfig::default();
        let (resolved, warnings) = cmd.resolve_environment(&config);
        assert!(warnings.is_empty());

        match &resolved.source {
            crate::environment::resolver::EnvironmentSource::Fallback => {
                assert_eq!(resolved.name, "development");
            }
            crate::environment::resolver::EnvironmentSource::AutoDetected(_) => {}
            other => panic!("Expected Fallback or AutoDetected, got {:?}", other),
        }
    }

    #[test]
    fn resolve_environment_uses_env_flag() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs {
            env: Some("staging".to_string()),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);

        let config = crate::config::BivvyConfig::default();
        let (resolved, warnings) = cmd.resolve_environment(&config);
        assert!(warnings.is_empty());

        assert_eq!(resolved.name, "staging");
        assert_eq!(
            resolved.source,
            crate::environment::resolver::EnvironmentSource::Flag
        );
    }

    #[test]
    fn resolve_environment_uses_config_default() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        let mut config = crate::config::BivvyConfig::default();
        config.settings.environment_profiles.default_environment = Some("production".to_string());
        let (resolved, warnings) = cmd.resolve_environment(&config);
        assert!(warnings.is_empty());

        assert_eq!(resolved.name, "production");
        assert_eq!(
            resolved.source,
            crate::environment::resolver::EnvironmentSource::ConfigDefault
        );
    }

    #[test]
    fn resolve_environment_flag_overrides_config_default() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs {
            env: Some("ci".to_string()),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);

        let mut config = crate::config::BivvyConfig::default();
        config.settings.environment_profiles.default_environment = Some("production".to_string());
        let (resolved, warnings) = cmd.resolve_environment(&config);
        assert!(warnings.is_empty());

        assert_eq!(resolved.name, "ci");
        assert_eq!(
            resolved.source,
            crate::environment::resolver::EnvironmentSource::Flag
        );
    }

    #[test]
    fn execute_shows_environment_in_header() {
        let config = r#"
app_name: Test Project
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs {
            env: Some("staging".to_string()),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();
    }

    #[test]
    fn execute_with_environment_default_workflow() {
        let config = r#"
app_name: Test Project
settings:
  environments:
    ci:
      default_workflow: quick
steps:
  hello:
    command: echo hello
  fast:
    command: echo fast
workflows:
  default:
    steps: [hello]
  quick:
    steps: [fast]
"#;
        let temp = setup_project(config);
        let args = RunArgs {
            env: Some("ci".to_string()),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn execute_explicit_workflow_overrides_env_default() {
        let config = r#"
app_name: Test Project
settings:
  environments:
    ci:
      default_workflow: quick
steps:
  hello:
    command: echo hello
  fast:
    command: echo fast
workflows:
  default:
    steps: [hello]
  quick:
    steps: [fast]
  custom:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs {
            env: Some("ci".to_string()),
            workflow: "custom".to_string(),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn resolve_steps_with_environment_applies_overrides() {
        let config_yaml = r#"
app_name: test
steps:
  hello:
    command: echo hello
    environments:
      ci:
        command: echo ci-hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config_yaml);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        let config = load_merged_config(temp.path()).unwrap();

        let (steps, _) = cmd
            .resolve_steps(&config, None, &mut MockUI::new())
            .unwrap();
        assert_eq!(steps.get("hello").unwrap().execution.command, "echo hello");

        let (steps, _) = cmd
            .resolve_steps(&config, Some("ci"), &mut MockUI::new())
            .unwrap();
        assert_eq!(
            steps.get("hello").unwrap().execution.command,
            "echo ci-hello"
        );
    }

    #[test]
    fn execute_ci_flag_shows_deprecation_warning() {
        let config = r#"
app_name: Test Project
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs {
            ci: true,
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.has_warning("--ci is deprecated"));
        assert!(ui.has_warning("--non-interactive"));
        assert!(ui.has_warning("--env ci"));
    }

    #[test]
    fn execute_without_ci_flag_no_deprecation_warning() {
        let config = r#"
app_name: Test Project
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(!ui.has_warning("--ci is deprecated"));
    }

    #[test]
    fn execute_warns_on_unknown_config_fields_but_still_runs() {
        let config = r#"
app_name: Test Project
settings:
  paralel: true
steps:
  hello:
    command: echo hello
    comand: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(
            ui.has_warning(
                "Unknown field 'paralel' in settings will be ignored. \
                 Run 'bivvy lint' to check your config."
            ),
            "expected a warning for the settings typo, got: {:?}",
            ui.warnings()
        );
        assert!(
            ui.has_warning(
                "Unknown field 'comand' in step 'hello' will be ignored. \
                 Run 'bivvy lint' to check your config."
            ),
            "expected a warning for the step typo, got: {:?}",
            ui.warnings()
        );
        assert!(result.success);
        assert_eq!(result.exit_code, 0);
    }

    #[test]
    fn execute_clean_config_has_no_unknown_field_warning() {
        let config = r#"
app_name: Test Project
settings:
  parallel: true
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(!ui.has_warning("will be ignored"));
    }

    #[test]
    fn summary_shows_recovery_detail() {
        let config = r#"
app_name: Test
steps:
  flaky:
    command: "if [ -f /tmp/bivvy_test_flaky ]; then exit 0; else touch /tmp/bivvy_test_flaky && exit 1; fi"
workflows:
  default:
    steps: [flaky]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_default_prompt_response("yes");
        ui.set_prompt_response("recovery_flaky", "retry");

        let _ = std::fs::remove_file("/tmp/bivvy_test_flaky");

        let result = cmd.execute(&mut ui).unwrap();
        assert!(result.success);

        let _ = std::fs::remove_file("/tmp/bivvy_test_flaky");
    }

    #[test]
    fn summary_shows_aborted_hint() {
        let config = r#"
app_name: Test
steps:
  broken:
    command: "exit 1"
workflows:
  default:
    steps: [broken]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_default_prompt_response("yes");
        ui.set_prompt_response("recovery_broken", "abort");

        let result = cmd.execute(&mut ui).unwrap();
        assert!(!result.success);
        assert_eq!(result.exit_code, 1);
    }

    #[test]
    fn vars_available_in_step_commands() {
        let config = r#"
app_name: Test
vars:
  greeting: "hello-from-vars"
steps:
  greet:
    command: "echo ${greeting}"
workflows:
  default:
    steps: [greet]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn computed_vars_available_in_step_commands() {
        let config = r#"
app_name: Test
vars:
  computed_val:
    command: "echo computed-output"
steps:
  use_var:
    command: "echo ${computed_val}"
workflows:
  default:
    steps: [use_var]
"#;
        let temp = setup_project(config);
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn execute_unknown_workflow_does_not_duplicate_message() {
        let config = r#"
app_name: test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = RunArgs {
            workflow: "nonexistent".to_string(),
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.has_error("Unknown workflow"));
    }

    #[test]
    fn build_options_diagnostic_funnel_defaults_to_config_value() {
        let temp = TempDir::new().unwrap();
        let args = RunArgs::default();
        let cmd = RunCommand::new(temp.path(), args);

        let config = crate::config::BivvyConfig::default();
        let options = cmd.build_options(&config);
        assert!(options.diagnostic_funnel);

        let mut config_off = crate::config::BivvyConfig::default();
        config_off.settings.execution.diagnostic_funnel = false;
        let options = cmd.build_options(&config_off);
        assert!(!options.diagnostic_funnel);
    }

    #[test]
    fn build_options_diagnostic_funnel_cli_flag_overrides_config() {
        let temp = TempDir::new().unwrap();

        let args = RunArgs {
            diagnostic_funnel: true,
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let mut config = crate::config::BivvyConfig::default();
        config.settings.execution.diagnostic_funnel = false;
        let options = cmd.build_options(&config);
        assert!(options.diagnostic_funnel);

        let args = RunArgs {
            no_diagnostic_funnel: true,
            ..Default::default()
        };
        let cmd = RunCommand::new(temp.path(), args);
        let config = crate::config::BivvyConfig::default();
        let options = cmd.build_options(&config);
        assert!(!options.diagnostic_funnel);
    }

    #[test]
    fn build_options_uses_the_force_flags() {
        let temp = TempDir::new().unwrap();
        let config = crate::config::BivvyConfig::default();
        let options_for = |args| RunCommand::new(temp.path(), args).build_options(&config);

        let named = options_for(RunArgs {
            force: vec!["lint".to_string()],
            ..Default::default()
        });
        assert_eq!(named.force, HashSet::from(["lint".to_string()]));
        assert!(!named.force_all);

        let all = options_for(RunArgs {
            force_all: true,
            ..Default::default()
        });
        assert!(all.force.is_empty());
        assert!(all.force_all);
    }

    #[test]
    fn build_options_leaves_the_force_settings_of_a_workflow_to_its_own_steps() {
        let temp = TempDir::new().unwrap();
        let config: crate::config::BivvyConfig = serde_yaml::from_str(
            "workflows: {default: {steps: [lint], force: [lint], force_all: true}}",
        )
        .unwrap();
        let args = RunArgs {
            workflow: "default".to_string(),
            ..Default::default()
        };

        let options = RunCommand::new(temp.path(), args).build_options(&config);

        assert!(options.force.is_empty());
        assert!(!options.force_all);
    }

    #[test]
    fn config_diagnostic_funnel_deserialization() {
        let yaml = r#"
app_name: test
settings:
  diagnostic_funnel: false
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let config: crate::config::BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(!config.settings.execution.diagnostic_funnel);

        let yaml_default = r#"
app_name: test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let config: crate::config::BivvyConfig = serde_yaml::from_str(yaml_default).unwrap();
        assert!(config.settings.execution.diagnostic_funnel);
    }

    #[test]
    fn resolve_steps_applies_slot_weight_precedence_defaults_step_and_env() {
        use crate::config::{SlotWeight, SlotWeightKeyword};

        let yaml = r#"
app_name: weight-precedence
settings:
  defaults:
    slot_weight: 2
steps:
  from-default:
    command: "true"
  from-step:
    command: "true"
    slot_weight: 3
  from-env:
    command: "true"
    slot_weight: 3
    environments:
      ci:
        slot_weight: all
  from-env-only:
    command: "true"
    environments:
      ci:
        slot_weight: 0
workflows:
  default:
    steps: [from-default, from-step, from-env, from-env-only]
"#;
        let temp = tempfile::TempDir::new().unwrap();
        let config: crate::config::BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let cmd = RunCommand::new(temp.path(), RunArgs::default());

        let (dev_steps, _) = cmd
            .resolve_steps(&config, Some("development"), &mut MockUI::new())
            .unwrap();
        assert_eq!(
            dev_steps["from-default"].behavior.slot_weight,
            Some(SlotWeight::Units(2))
        );
        assert_eq!(
            dev_steps["from-step"].behavior.slot_weight,
            Some(SlotWeight::Units(3))
        );
        assert_eq!(
            dev_steps["from-env"].behavior.slot_weight,
            Some(SlotWeight::Units(3))
        );
        assert_eq!(
            dev_steps["from-env-only"].behavior.slot_weight,
            Some(SlotWeight::Units(2))
        );

        let (ci_steps, _) = cmd
            .resolve_steps(&config, Some("ci"), &mut MockUI::new())
            .unwrap();
        assert_eq!(
            ci_steps["from-default"].behavior.slot_weight,
            Some(SlotWeight::Units(2))
        );
        assert_eq!(
            ci_steps["from-step"].behavior.slot_weight,
            Some(SlotWeight::Units(3))
        );
        assert_eq!(
            ci_steps["from-env"].behavior.slot_weight,
            Some(SlotWeight::Keyword(SlotWeightKeyword::All))
        );
        assert_eq!(
            ci_steps["from-env-only"].behavior.slot_weight,
            Some(SlotWeight::Units(0))
        );
    }

    #[test]
    fn validate_only_steps_reports_missing_steps_and_suggests_matching_workflow() {
        let temp = TempDir::new().unwrap();
        let workflows_dir = temp.path().join(".bivvy").join("workflows");
        std::fs::create_dir_all(&workflows_dir).unwrap();
        std::fs::write(
            workflows_dir.join("rust-tests.yml"),
            r#"
description: "Split test workflow"
steps:
  split-lint:
    command: "rustc --version"
workflow:
  steps: [split-lint]
"#,
        )
        .unwrap();

        let config: crate::config::BivvyConfig = serde_yaml::from_str(
            r#"
app_name: Test
steps:
  alpha:
    command: "rustc --version"
  lint-check:
    command: "rustc --version"
  doc-tests:
    command: "rustc --version"
workflows:
  default:
    steps: [alpha]
  commit:
    steps: [lint-check, doc-tests]
"#,
        )
        .unwrap();
        let default_steps = vec!["alpha".to_string()];

        assert!(validate_only_steps(
            &[],
            "default",
            "default",
            &default_steps,
            &config,
            temp.path()
        )
        .is_none());
        assert!(validate_only_steps(
            &["alpha".to_string()],
            "default",
            "default",
            &default_steps,
            &config,
            temp.path()
        )
        .is_none());

        let inline_err = validate_only_steps(
            &["lint-check".to_string()],
            "default",
            "default",
            &default_steps,
            &config,
            temp.path(),
        )
        .unwrap();
        assert!(inline_err.contains("Step 'lint-check' is not in workflow 'default'"));
        assert!(inline_err.contains("Try: bivvy run -w commit --only=lint-check"));

        let split_err = validate_only_steps(
            &["split-lint".to_string()],
            "default",
            "default",
            &default_steps,
            &config,
            temp.path(),
        )
        .unwrap();
        assert!(split_err.contains("Try: bivvy run -w rust-tests --only=split-lint"));

        let mixed_err = validate_only_steps(
            &[
                "alpha".to_string(),
                "doc-tests".to_string(),
                "lint-check".to_string(),
                "doc-tests".to_string(),
            ],
            "default",
            "default",
            &default_steps,
            &config,
            temp.path(),
        )
        .unwrap();
        assert_eq!(
            mixed_err,
            "Steps 'doc-tests', 'lint-check' are not in workflow 'default'. Found in other workflows: 'doc-tests' (commit), 'lint-check' (commit). Available steps in 'default': alpha."
        );

        let shadowed_err = validate_only_steps(
            &["alpha".to_string()],
            "commit",
            "commit",
            &["lint-check".to_string(), "doc-tests".to_string()],
            &config,
            temp.path(),
        )
        .unwrap();
        assert!(
            !shadowed_err.contains("Try: bivvy run -w default"),
            "must not suggest shadowed -w default: {shadowed_err}"
        );
        assert!(shadowed_err.contains("Found in other workflows: 'alpha' (default)."));
    }

    #[test]
    fn validate_only_steps_for_step_run_reports_unknown_steps() {
        let selected = vec!["install_deps".to_string(), "migrate_db".to_string()];

        assert!(validate_only_steps_for_step_run(&[], &selected).is_none());
        assert!(
            validate_only_steps_for_step_run(&["install_deps".to_string()], &selected).is_none()
        );

        let single = validate_only_steps_for_step_run(&["typo".to_string()], &selected).unwrap();
        assert_eq!(
            single,
            "Step 'typo' is not in the selected --step list. Available steps: install_deps, migrate_db."
        );

        let multi = validate_only_steps_for_step_run(
            &[
                "install_deps".to_string(),
                "ghost_a".to_string(),
                "ghost_b".to_string(),
                "ghost_a".to_string(),
            ],
            &selected,
        )
        .unwrap();
        assert_eq!(
            multi,
            "Steps 'ghost_a', 'ghost_b' are not in the selected --step list. Available steps: install_deps, migrate_db."
        );
    }
}
