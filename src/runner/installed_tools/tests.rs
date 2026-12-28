use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use tempfile::TempDir;

use crate::cli::exit_code_for_workflow;
use crate::config::interpolation::InterpolationContext;
use crate::config::BivvyConfig;
use crate::logging::EventBus;
use crate::registry::Registry;
use crate::requirements::checker::GapChecker;
use crate::requirements::install_environment::{context_for, InstallEnvironment};
use crate::requirements::installer::InstallerContext;
use crate::requirements::probe::{EnvironmentProbe, ProbeEnvironment};
use crate::requirements::registry::{Platform, RequirementRegistry};
use crate::requirements::status::RequirementStatus;
use crate::runner::display::MockWorkflowDisplay;
use crate::runner::json_report::StepRunDecision;
use crate::runner::{
    RunChannels, RunContext, RunInputs, RunOptions, WorkflowResult, WorkflowRunner,
};
use crate::state::SatisfactionCache;
use crate::steps::ResolvedStep;
use crate::ui::MockUI;

/// A project with one step that runs `bivvy-demo`, a program that writes down its own
/// path. Installing it copies it to a folder that is not on the PATH of the run.
struct DemoProject {
    temp: TempDir,
    config: BivvyConfig,
}

impl DemoProject {
    fn new(parallel: bool) -> Self {
        let temp = TempDir::new().unwrap();
        let config = format!(
            r#"
settings: {{parallel: {parallel}}}
requirements:
  demo:
    check: {{type: command_succeeds, command: bivvy-demo}}
    install_command: mkdir -p "$HOME/.local/bin" && cp download/bivvy-demo "$HOME/.local/bin/"
steps:
  build: {{command: bivvy-demo > used.txt, requires: [demo]}}
workflows:
  default: {{steps: [build]}}
"#
        );
        let project = Self {
            temp,
            config: serde_yaml::from_str(&config).unwrap(),
        };
        project.add_program("download/bivvy-demo");
        project
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn add_program(&self, name: &str) {
        let program = self.path(name);
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "#!/bin/sh\necho \"$0\"\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn vars(&self) -> HashMap<String, String> {
        HashMap::from([
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("HOME".to_string(), self.path("home").display().to_string()),
        ])
    }

    fn installer(&self) -> InstallerContext {
        InstallerContext {
            check_network: Box::new(|| true),
            ..context_for(InstallEnvironment {
                project_root: self.temp.path().to_path_buf(),
                vars: self.vars(),
                project_vars: HashMap::new(),
                secret_env: Vec::new(),
                templates: Registry::new(None).unwrap(),
                platform: Platform::current(),
            })
        }
    }

    fn run(&self, seen: Option<RequirementStatus>) -> StepRunDecision {
        let root = self.temp.path();
        let registry = RequirementRegistry::new().with_custom(&self.config.requirements);
        let probe = EnvironmentProbe::for_environment(ProbeEnvironment {
            vars: self.vars(),
            homebrew_prefixes: Vec::new(),
        });
        let mut checker = GapChecker::new(&registry, &probe, root);
        if let Some(status) = seen {
            checker.seed_cache("demo", status);
        }
        let steps = self
            .config
            .steps
            .iter()
            .map(|(name, step)| (name.clone(), ResolvedStep::from_config(name, step, None)))
            .collect();
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        let result = WorkflowRunner::new(&self.config, steps)
            .with_installer(self.installer())
            .run_with_ui(
                &RunContext {
                    options: &RunOptions::default(),
                    interpolation: &InterpolationContext::new(),
                    project_root: root,
                    base_env: &HashMap::new(),
                    process_env: &self.vars(),
                },
                RunInputs {
                    gap_checker: Some(&mut checker),
                    state: None,
                    satisfaction_cache: &mut SatisfactionCache::empty(
                        root.join("satisfaction.json"),
                    ),
                },
                RunChannels {
                    ui: &mut ui,
                    workflow_display: &mut MockWorkflowDisplay::new(),
                    event_bus: &mut EventBus::new(),
                },
                false,
                &HashMap::new(),
            )
            .unwrap();
        result.step_reports[0].decision
    }

    fn program_the_step_used(&self) -> String {
        fs::read_to_string(self.path("used.txt")).unwrap()
    }
}

#[test]
fn step_finds_a_tool_that_was_just_installed() {
    for parallel in [false, true] {
        let project = DemoProject::new(parallel);

        assert_eq!(project.run(None), StepRunDecision::Passed);

        let installed = project.path("home/.local/bin/bivvy-demo");
        assert_eq!(
            project.program_the_step_used(),
            format!("{}\n", installed.display())
        );
    }
}

#[test]
fn step_finds_a_tool_that_was_just_activated() {
    for parallel in [false, true] {
        let project = DemoProject::new(parallel);
        project.add_program("demoenv/bin/bivvy-demo");
        let program = project.path("demoenv/bin/bivvy-demo");
        let inactive = RequirementStatus::Inactive {
            manager: "demoenv".to_string(),
            binary_path: program.clone(),
            activation_hint: "Activate demoenv".to_string(),
        };

        assert_eq!(project.run(Some(inactive)), StepRunDecision::Passed);

        assert_eq!(
            project.program_the_step_used(),
            format!("{}\n", program.display())
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum Runner {
    WithUi { interactive: bool },
    Library,
}

const RUNNERS: [Runner; 3] = [
    Runner::WithUi { interactive: true },
    Runner::WithUi { interactive: false },
    Runner::Library,
];

const SILENT_MISE: &str = "sleep 600";

const WORKING_MISE: &str = r#"folder="$HOME/.local/share/mise/installs/ruby/3.2.2"
case "$1" in
  install) mkdir -p "$folder/bin" && cp download/bivvy-demo "$folder/bin/ruby" ;;
  ls) echo '[{"version": "3.2.2"}]' ;;
  where) [ -d "$folder" ] && echo "$folder" ;;
esac"#;

/// A project on a machine whose PATH has only `bin`, with a stand-in mise that notes
/// every call.
struct MiseProject {
    project: DemoProject,
    config: BivvyConfig,
}

impl MiseProject {
    fn new(parallel: bool, mise: &str, steps: &str) -> Self {
        let project = DemoProject::new(parallel);
        project.add_program("bin/mise");
        for program in ["sh", "sleep", "mkdir", "cp"] {
            let link = project.path("bin").join(program);
            std::os::unix::fs::symlink(format!("/bin/{program}"), link).unwrap();
        }
        let mise = format!("#!/bin/sh\necho \"$*\" >> mise-calls.txt\n{mise}\n");
        fs::write(project.path("bin/mise"), mise).unwrap();
        let config = format!(
            r#"
settings: {{parallel: {parallel}, max_parallel: 2}}
requirements:
  demo: {{check: {{type: command_succeeds, command: bivvy-demo}}}}
{steps}"#
        );
        Self {
            project,
            config: serde_yaml::from_str(&config).unwrap(),
        }
    }

    fn run(&self, runner: Runner) -> (WorkflowResult, MockUI) {
        let vars = HashMap::from(
            [("PATH", "bin"), ("HOME", "home")]
                .map(|(name, folder)| (name.to_string(), self.project.path(folder)))
                .map(|(name, folder)| (name, folder.display().to_string())),
        );
        let registry = RequirementRegistry::new().with_custom(&self.config.requirements);
        let probe = EnvironmentProbe::for_environment(ProbeEnvironment {
            vars: vars.clone(),
            homebrew_prefixes: Vec::new(),
        });
        let root = self.project.temp.path();
        let mut checker = GapChecker::new(&registry, &probe, root);
        checker.limit_lookups(Duration::from_secs(3));
        let steps = self
            .config
            .steps
            .iter()
            .map(|(name, step)| (name.clone(), ResolvedStep::from_config(name, step, None)))
            .collect();
        let context = RunContext {
            options: &RunOptions::default(),
            interpolation: &InterpolationContext::new(),
            project_root: root,
            base_env: &HashMap::new(),
            process_env: &vars,
        };
        let mut ui = MockUI::new();
        let mut workflow =
            WorkflowRunner::new(&self.config, steps).with_installer(self.project.installer());
        let result = match runner {
            Runner::Library => {
                workflow.run_with_progress(&context, Some(&mut checker), None, |_| {})
            }
            Runner::WithUi { interactive } => {
                ui.set_interactive(interactive);
                workflow.run_with_ui(
                    &context,
                    RunInputs {
                        gap_checker: Some(&mut checker),
                        state: None,
                        satisfaction_cache: &mut SatisfactionCache::empty(
                            root.join("satisfaction.json"),
                        ),
                    },
                    RunChannels {
                        ui: &mut ui,
                        workflow_display: &mut MockWorkflowDisplay::new(),
                        event_bus: &mut EventBus::new(),
                    },
                    false,
                    &HashMap::new(),
                )
            }
        };
        (result.unwrap(), ui)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.project.path(name)).unwrap_or_default()
    }
}

#[test]
fn version_manager_that_does_not_answer_is_asked_once_for_all_steps() {
    let steps = r#"
steps:
  build: {command: ruby build.rb, requires: [ruby]}
  notes: {command: echo note > notes.txt}
  report: {command: echo report > report.txt, depends_on: [notes]}
  test: {command: ruby test.rb, requires: [ruby], depends_on: [report]}
workflows:
  default: {steps: [build, notes, report, test]}
"#;
    for parallel in [false, true] {
        for runner in [Runner::WithUi { interactive: false }, Runner::Library] {
            let project = MiseProject::new(parallel, SILENT_MISE, steps);

            let (result, _) = project.run(runner);

            assert_eq!(exit_code_for_workflow(&result), 6);
            assert_eq!(project.read("notes.txt"), "note\n");
            assert_eq!(
                project.read("mise-calls.txt"),
                "ls --current --json ruby\nwhere ruby@latest\n",
                "parallel: {parallel}, {runner:?}"
            );
        }
    }
}

/// Run `setup`, then a step that needs `tool`, in every runner. Before both, a step
/// that is already satisfied has looked for the tool.
fn assert_later_step_uses(setup: &str, tool: &str, program: &str, installed: &str) {
    for parallel in [false, true] {
        for runner in RUNNERS {
            let steps = format!(
                r#"
steps:
  done: {{command: {program}, requires: [{tool}], check: {{type: presence, target: download/bivvy-demo, kind: file}}}}
  setup: {{command: {setup}, depends_on: [done]}}
  build: {{command: {program} > used.txt, requires: [{tool}], depends_on: [setup]}}
workflows:
  default: {{steps: [done, setup, build]}}
"#
            );
            let project = MiseProject::new(parallel, WORKING_MISE, &steps);

            let (result, ui) = project.run(runner);

            let case = format!("parallel: {parallel}, {runner:?}");
            assert_eq!(exit_code_for_workflow(&result), 0, "{case}");
            assert_eq!(ui.prompts_shown(), [""; 0], "{case}");
            let installed = project.project.path(installed);
            assert_eq!(
                project.read("used.txt"),
                format!("{}\n", installed.display()),
                "{case}"
            );
        }
    }
}

#[test]
fn language_that_an_earlier_step_installs_is_found() {
    assert_later_step_uses(
        "mise install",
        "ruby",
        "ruby",
        "home/.local/share/mise/installs/ruby/3.2.2/bin/ruby",
    );
}

#[test]
fn tool_that_an_earlier_step_puts_on_the_path_is_found() {
    assert_later_step_uses(
        "cp download/bivvy-demo bin/bivvy-demo",
        "demo",
        "bivvy-demo",
        "bin/bivvy-demo",
    );
}

#[test]
fn language_that_was_missing_for_an_earlier_step_is_found_after_its_install() {
    let steps = r#"
steps:
  early: {command: ruby, requires: [ruby]}
  setup: {command: mise install}
  build: {command: ruby > used.txt, requires: [ruby], depends_on: [setup]}
workflows:
  default: {steps: [early, setup, build]}
"#;
    for parallel in [false, true] {
        for runner in [Runner::WithUi { interactive: false }, Runner::Library] {
            let project = MiseProject::new(parallel, WORKING_MISE, steps);

            let (result, _) = project.run(runner);

            let case = format!("parallel: {parallel}, {runner:?}");
            assert_eq!(exit_code_for_workflow(&result), 6, "{case}");
            let installed = "home/.local/share/mise/installs/ruby/3.2.2/bin/ruby";
            let installed = project.project.path(installed);
            assert_eq!(
                project.read("used.txt"),
                format!("{}\n", installed.display()),
                "{case}"
            );
        }
    }
}
