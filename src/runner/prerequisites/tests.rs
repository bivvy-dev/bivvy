mod activation;
mod asking;
mod blocking;
mod library_runners;
mod lookups;
mod preconditions;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;

use crate::cli::exit_code_for_workflow;
use crate::config::interpolation::InterpolationContext;
use crate::config::BivvyConfig;
use crate::error::Result;
use crate::logging::EventBus;
use crate::requirements::checker::GapChecker;
use crate::requirements::installer::{self, InstallerContext};
use crate::requirements::probe::EnvironmentProbe;
use crate::requirements::registry::{Requirement, RequirementCheck, RequirementRegistry};
use crate::requirements::status::RequirementStatus;
use crate::runner::display::MockWorkflowDisplay;
use crate::runner::json_report::{BlockReasonKind, StepRunDecision, StepRunReport};
use crate::runner::{
    RunChannels, RunContext, RunInputs, RunOptions, WorkflowResult, WorkflowRunner,
};
use crate::state::{SatisfactionCache, StepResultStore};
use crate::steps::ResolvedStep;
use crate::ui::MockUI;

const REQUIREMENTS: &str = r#"
requirements:
  demo:
    check: {type: file_exists, path: "FOLDER/demo"}
    install_template: demo-install
    install_hint: Get demo
  manual:
    check: {type: file_exists, path: "FOLDER/manual"}
    install_hint: Get manual
  daemon:
    check: {type: service_reachable, command: "test -f 'FOLDER/daemon'"}
    install_hint: Start the daemon
  counted:
    check: {type: command_succeeds, command: "echo run >> 'FOLDER/lookups'"}
"#;

const DECLINED: &str =
    "Blocked (demo is missing: you declined the install). Next: Get demo, then run bivvy again";
const INSTALL_DEMO: &str = "install_demo";
const SHIMMED: &str = "bivvy-shimmed-tool";
const NOBODY_ASKED: &str = "Blocked (demo is missing: nobody can be asked about installing it). Next: run bivvy in a terminal without --non-interactive. Install hint: Get demo";
const MANUAL_MISSING: &str =
    "Blocked (manual is missing: bivvy can't install it). Next: Get manual, then run bivvy again";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Install {
    Works,
    Fails,
    LeavesItMissing,
    HasNoNetwork,
}

struct Attempt<'a> {
    install: Install,
    answers: &'a [(&'a str, &'a str)],
    failing_prompt: Option<&'a str>,
    seen: Vec<(&'a str, RequirementStatus)>,
    options: RunOptions,
    interactive: bool,
    has_empty_path: bool,
}

impl Default for Attempt<'_> {
    fn default() -> Self {
        Self {
            install: Install::Works,
            answers: &[],
            failing_prompt: None,
            seen: Vec::new(),
            options: RunOptions::default(),
            interactive: true,
            has_empty_path: false,
        }
    }
}

/// The ways to start a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    Interactive,
    NonInteractive,
    Library,
}

const EVERY_START: [Start; 3] = [Start::Interactive, Start::NonInteractive, Start::Library];

struct Ran {
    result: WorkflowResult,
    ui: MockUI,
}

impl Ran {
    fn exit_code(&self) -> i32 {
        exit_code_for_workflow(&self.result)
    }

    fn step(&self, name: &str) -> &StepRunReport {
        self.result
            .step_reports
            .iter()
            .find(|report| report.name == name)
            .unwrap()
    }

    fn reason(&self, name: &str) -> &str {
        self.step(name).decision_reason.as_deref().unwrap_or("")
    }

    fn assert_blocked(&self, name: &str, kind: BlockReasonKind, reason: &str) {
        assert_eq!(self.reason(name), reason);
        assert_eq!(self.step(name).decision, StepRunDecision::Blocked);
        assert_eq!(self.step(name).block_reason, Some(kind));
        assert!(!self.step(name).ran);
    }

    fn assert_not_run_because(&self, name: &str, decision: StepRunDecision) {
        assert_eq!(self.step(name).decision, decision, "{}", self.reason(name));
        assert!(!self.step(name).ran);
        assert_eq!(self.exit_code(), 0);
    }

    fn assert_nothing_asked(&self) {
        let prompts = self.ui.prompts_shown();
        assert!(prompts.is_empty(), "{prompts:?}");
        let warnings = self.ui.warnings();
        assert!(warnings.is_empty(), "{warnings:?}");
    }
}

/// A project whose tools are files in a folder outside it.
struct ToolProject {
    temp: TempDir,
    config: BivvyConfig,
}

impl ToolProject {
    /// Create a project from `steps`, in which FOLDER is the folder with the tools.
    fn new(parallel: bool, steps: &str) -> Self {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join("project")).unwrap();
        fs::write(temp.path().join("project/input.txt"), "first").unwrap();
        let config = format!("settings: {{parallel: {parallel}}}\n{REQUIREMENTS}{steps}")
            .replace("FOLDER", temp.path().to_str().unwrap());
        Self {
            temp,
            config: serde_yaml::from_str(&config).unwrap(),
        }
    }

    /// Create a project with one step called `build` that needs `tool`.
    fn building_with(parallel: bool, tool: &str, fields: &str) -> Self {
        let fields: String = fields
            .lines()
            .map(|line| format!("    {}\n", line.trim()))
            .collect();
        Self::new(
            parallel,
            &format!(
                "steps:\n  build:\n    command: \"echo run >> 'FOLDER/built'\"\n    input_files: [input.txt]\n    requires: [{tool}]\n{fields}workflows:\n  default:\n    steps: [build]\n"
            ),
        )
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn add(&self, name: &str) {
        fs::write(self.path(name), "").unwrap();
    }

    fn remove(&self, name: &str) {
        fs::remove_file(self.path(name)).unwrap();
    }

    fn runs(&self, name: &str) -> usize {
        fs::read_to_string(self.path(name))
            .map(|runs| runs.lines().count())
            .unwrap_or(0)
    }

    fn installer(&self, install: Install) -> InstallerContext {
        let demo = self.path("demo");
        let activated = self.path("activated");
        InstallerContext {
            run_command: Box::new(move |_| match install {
                Install::Works => fs::write(&demo, "").is_ok(),
                Install::LeavesItMissing => true,
                Install::Fails | Install::HasNoNetwork => false,
            }),
            run_project_command: Box::new(|_| false),
            check_network: Box::new(move || install != Install::HasNoNetwork),
            prepend_path: Box::new(move |_| fs::write(&activated, "").unwrap()),
            resolve_install_command: Box::new(|template| Some(format!("run {template}"))),
            mask_secrets: Box::new(str::to_string),
        }
    }

    fn runner(&self, installer: InstallerContext) -> WorkflowRunner<'_> {
        let steps = self
            .config
            .steps
            .iter()
            .map(|(name, step)| (name.clone(), ResolvedStep::from_config(name, step, None)))
            .collect();
        WorkflowRunner::new(&self.config, steps)
            .with_step_results(StepResultStore::load(self.path("step-results.json")))
            .with_installer(installer)
    }

    fn registry(&self) -> RequirementRegistry {
        let mut registry = RequirementRegistry::new().with_custom(&self.config.requirements);
        registry.insert(
            SHIMMED.to_string(),
            Requirement {
                name: SHIMMED.to_string(),
                checks: vec![RequirementCheck::ManagedCommand {
                    command: SHIMMED.to_string(),
                    managed_path_patterns: vec![],
                    system_path_patterns: vec![],
                    version_file: Some("input.txt".to_string()),
                }],
                install_template: None,
                install_hint: None,
                depends_on: vec![],
                install_requires: None,
            },
        );
        registry
    }

    fn probe(&self) -> EnvironmentProbe {
        EnvironmentProbe::run_with_env(|name| match name {
            "RBENV_ROOT" => Ok(self.path("rbenv").display().to_string()),
            "PYENV_ROOT" => Ok(self.path("pyenv").display().to_string()),
            "VOLTA_HOME" => Ok(self.path("volta").display().to_string()),
            "HOMEBREW_PREFIX" => Ok(self.path("homebrew").display().to_string()),
            _ => Err(std::env::VarError::NotPresent),
        })
    }

    /// Add a version manager that is not active, with the tool `SHIMMED`.
    #[cfg(unix)]
    fn add_inactive_manager(&self) {
        self.add_program("rbenv/bin/rbenv");
        self.add_program(&format!("rbenv/shims/{SHIMMED}"));
    }

    #[cfg(unix)]
    fn add_program(&self, path: &str) {
        use std::os::unix::fs::PermissionsExt;
        let program = self.path(path);
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "#!/bin/sh\necho shimmed\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Return the environment of the run. With an empty PATH, only `sh` is on it.
    fn process_env(&self, has_empty_path: bool) -> HashMap<String, String> {
        let mut env: HashMap<String, String> = std::env::vars().collect();
        #[cfg(unix)]
        if has_empty_path {
            let folder = self.path("only-sh");
            fs::create_dir_all(&folder).unwrap();
            if !folder.join("sh").exists() {
                std::os::unix::fs::symlink("/bin/sh", folder.join("sh")).unwrap();
            }
            env.insert("PATH".to_string(), folder.display().to_string());
        }
        env
    }

    fn try_run(
        &self,
        attempt: Attempt<'_>,
        installer: InstallerContext,
    ) -> (Result<WorkflowResult>, MockUI) {
        let registry = self.registry();
        let probe = self.probe();
        let root = self.path("project");
        let process_env = self.process_env(attempt.has_empty_path);
        let mut checker = GapChecker::new(&registry, &probe, &root)
            .with_search_path(process_env.get("PATH").map(String::as_str));
        for (name, status) in attempt.seen {
            checker.seed_cache(name, status);
        }
        let mut ui = MockUI::new();
        ui.set_interactive(attempt.interactive);
        for (key, answer) in attempt.answers {
            ui.set_prompt_response(key, answer);
        }
        if let Some(key) = attempt.failing_prompt {
            ui.fail_prompt(key);
        }
        let result = self.runner(installer).run_with_ui(
            &RunContext {
                options: &attempt.options,
                interpolation: &InterpolationContext::new(),
                project_root: &root,
                base_env: &HashMap::new(),
                process_env: &process_env,
            },
            RunInputs {
                gap_checker: Some(&mut checker),
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(self.path("satisfaction.json")),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut MockWorkflowDisplay::new(),
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        );
        (result, ui)
    }

    fn run(&self, attempt: Attempt<'_>) -> Ran {
        let installer = self.installer(attempt.install);
        self.run_with(attempt, installer)
    }

    fn run_with(&self, attempt: Attempt<'_>, installer: InstallerContext) -> Ran {
        let (result, ui) = self.try_run(attempt, installer);
        Ran {
            result: result.unwrap(),
            ui,
        }
    }

    /// Run with the real activation and return the exit code. Fails if anything is asked.
    fn activate_and_run(&self, start: Start, has_empty_path: bool) -> i32 {
        let installer = installer::default_context();
        if start == Start::Library {
            let result = self.library_run(&RunOptions::default(), has_empty_path, installer);
            return exit_code_for_workflow(&result);
        }
        let attempt = Attempt {
            interactive: start == Start::Interactive,
            has_empty_path,
            ..Attempt::default()
        };
        let ran = self.run_with(attempt, installer);
        ran.assert_nothing_asked();
        ran.exit_code()
    }

    fn run_as_library(&self) -> WorkflowResult {
        self.run_as_library_with(&RunOptions::default())
    }

    fn run_as_library_with(&self, options: &RunOptions) -> WorkflowResult {
        self.library_run(options, false, self.installer(Install::Works))
    }

    fn library_run(
        &self,
        options: &RunOptions,
        has_empty_path: bool,
        installer: InstallerContext,
    ) -> WorkflowResult {
        let registry = self.registry();
        let probe = self.probe();
        let root = self.path("project");
        let process_env = self.process_env(has_empty_path);
        let mut checker = GapChecker::new(&registry, &probe, &root)
            .with_search_path(process_env.get("PATH").map(String::as_str));
        self.runner(installer)
            .run_with_progress(
                &RunContext {
                    options,
                    interpolation: &InterpolationContext::new(),
                    project_root: &root,
                    base_env: &HashMap::new(),
                    process_env: &process_env,
                },
                Some(&mut checker),
                None,
                |_| {},
            )
            .unwrap()
    }
}

fn system_version() -> RequirementStatus {
    RequirementStatus::SystemOnly {
        path: PathBuf::from("/usr/bin/demo"),
        install_template: Some("demo-install".to_string()),
        warning: "System demo detected".to_string(),
    }
}

fn inactive() -> RequirementStatus {
    RequirementStatus::Inactive {
        manager: "demoenv".to_string(),
        binary_path: PathBuf::from("/demoenv/bin/demo"),
        activation_hint: "demoenv init".to_string(),
    }
}

fn stopped_service() -> RequirementStatus {
    RequirementStatus::ServiceDown {
        binary_present: true,
        install_template: None,
        start_command: Some("demo start".to_string()),
        start_hint: "Start demo".to_string(),
    }
}

const PRESENT: &str = "{type: presence, target: input.txt, kind: file}";
const ABSENT: &str = "{type: presence, target: absent.txt, kind: file}";
const NEEDS_DEMO: &str = "{type: execution, command: \"test -f 'FOLDER/demo'\"}";

const BUILD_AND_PACKAGE: &str = r#"
steps:
  build:
    command: "echo run >> 'FOLDER/built'"
    requires: [TOOL]
  package:
    command: "echo run >> 'FOLDER/packaged'"
    depends_on: [build]
  docs:
    command: "echo run >> 'FOLDER/documented'"
workflows:
  default:
    steps: [build, package, docs]
"#;
